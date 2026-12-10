//! JSON with comments and trailing commas: a span-preserving parser and member edits, as
//! `src/install/jsonc.ts`. Edits splice the original text, so everything else stays byte-identical.
//! Offsets are byte offsets into the UTF-8 text.
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value};

fn fail(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    Array,
    Str,
    Literal,
}

struct Member {
    key: String,
    key_start: usize,
    value: Node,
}

struct Node {
    start: usize,
    end: usize,
    kind: Kind,
    members: Vec<Member>,
}

struct Parser<'a> {
    text: &'a str,
    b: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        // Skip only the leading BOM so all spans still index the original text.
        let pos = if text.starts_with('\u{feff}') { 3 } else { 0 };
        Self {
            text,
            b: text.as_bytes(),
            pos,
        }
    }

    fn at(&self, pos: usize) -> Option<u8> {
        self.b.get(pos).copied()
    }

    fn fail<T>(&self, message: &str) -> Result<T, CoreError> {
        Err(fail(format!("{message} at offset {}", self.pos)))
    }

    fn skip(&mut self) -> Result<(), CoreError> {
        while let Some(c) = self.at(self.pos) {
            if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else if self.b[self.pos..].starts_with(b"//") {
                while self.at(self.pos).is_some_and(|c| c != b'\n') {
                    self.pos += 1;
                }
            } else if self.b[self.pos..].starts_with(b"/*") {
                match self.text[self.pos + 2..].find("*/") {
                    Some(i) => self.pos += 2 + i + 2,
                    None => return self.fail("unterminated comment"),
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn read_string(&mut self) -> Result<String, CoreError> {
        let start = self.pos;
        self.pos += 1;
        while let Some(c) = self.at(self.pos) {
            self.pos += 1;
            if c == b'\\' {
                self.pos += 1;
            } else if c == b'"' {
                let slice = self.text.get(start..self.pos);
                return match slice.and_then(|s| serde_json::from_str::<String>(s).ok()) {
                    Some(s) => Ok(s),
                    None => self.fail("invalid string"),
                };
            }
        }
        self.fail("unterminated string")
    }

    fn value(&mut self) -> Result<Node, CoreError> {
        self.skip()?;
        let start = self.pos;
        let mut members = Vec::new();
        let kind;
        match self.at(self.pos) {
            Some(open @ (b'{' | b'[')) => {
                kind = if open == b'{' {
                    Kind::Object
                } else {
                    Kind::Array
                };
                let close = if open == b'{' { b'}' } else { b']' };
                self.pos += 1;
                self.skip()?;
                while self.at(self.pos) != Some(close) {
                    if kind == Kind::Object {
                        let key_start = self.pos;
                        if self.at(self.pos) != Some(b'"') {
                            return self.fail("expected object key");
                        }
                        let key = self.read_string()?;
                        self.skip()?;
                        if self.at(self.pos) != Some(b':') {
                            return self.fail("expected colon");
                        }
                        self.pos += 1;
                        members.push(Member {
                            key,
                            key_start,
                            value: self.value()?,
                        });
                    } else {
                        self.value()?;
                    }
                    self.skip()?;
                    if self.at(self.pos) == Some(close) {
                        break;
                    }
                    if self.at(self.pos) != Some(b',') {
                        return self.fail("expected comma");
                    }
                    self.pos += 1;
                    self.skip()?;
                }
                self.pos += 1;
            }
            Some(b'"') => {
                kind = Kind::Str;
                self.read_string()?;
            }
            _ => {
                kind = Kind::Literal;
                match literal_len(&self.b[self.pos.min(self.b.len())..]) {
                    Some(n) => self.pos += n,
                    None => return self.fail("expected value"),
                }
            }
        }
        Ok(Node {
            start,
            end: self.pos,
            kind,
            members,
        })
    }
}

/// `true|false|null|-?(0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?` at the start of `b`.
fn literal_len(b: &[u8]) -> Option<usize> {
    for word in [&b"true"[..], b"false", b"null"] {
        if b.starts_with(word) {
            return Some(word.len());
        }
    }
    let digits = |from: usize| {
        b[from.min(b.len())..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let mut i = usize::from(b.first() == Some(&b'-'));
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(c) if c.is_ascii_digit() => i += digits(i),
        _ => return None,
    }
    if b.get(i) == Some(&b'.') && digits(i + 1) > 0 {
        i += 1 + digits(i + 1);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let j = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        if digits(j) > 0 {
            i = j + digits(j);
        }
    }
    Some(i)
}

fn parse_root(text: &str) -> Result<Node, CoreError> {
    let mut parser = Parser::new(text);
    parser.skip()?;
    if parser.at(parser.pos) != Some(b'{') {
        return parser.fail("top level must be an object");
    }
    let root = parser.value()?;
    parser.skip()?;
    if parser.pos != text.len() {
        return parser.fail("unexpected text after root");
    }
    Ok(root)
}

/// Comments become one space and trailing commas disappear; strings are untouched.
pub fn strip_jsonc(text: &str) -> Result<String, CoreError> {
    let mut parser = Parser::new(text);
    let mut out = String::new();
    while parser.pos < text.len() {
        let start = parser.pos;
        let c = parser.b[start];
        if c == b'"' {
            parser.read_string()?;
            out.push_str(&text[start..parser.pos]);
        } else if parser.b[start..].starts_with(b"//") || parser.b[start..].starts_with(b"/*") {
            parser.skip()?;
            out.push(' ');
        } else if c == b',' {
            parser.pos += 1;
            parser.skip()?;
            if !matches!(parser.at(parser.pos), Some(b'}' | b']')) {
                out.push(',');
            }
            parser.pos = start + 1;
        } else {
            let ch = text[start..].chars().next().unwrap_or(' ');
            out.push(ch);
            parser.pos += ch.len_utf8();
        }
    }
    Ok(out)
}

/// `JSON.parse` keeps integral numbers integral; serde keeps `1.0` a float. Make them match.
pub fn normalize(value: &mut Value) {
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && n.as_i64().is_none()
                && n.as_u64().is_none()
                && f.fract() == 0.0
                && f.abs() < 9_007_199_254_740_992.0
            {
                *value = Value::from(f as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(map) => map.values_mut().for_each(normalize),
        _ => {}
    }
}

fn parse_value(text: &str) -> Result<Value, CoreError> {
    let mut value: Value = serde_json::from_str(&strip_jsonc(text)?)
        .map_err(|e| fail(format!("invalid JSON: {e}")))?;
    normalize(&mut value);
    Ok(value)
}

pub fn parse_jsonc(text: &str) -> Result<Map<String, Value>, CoreError> {
    parse_root(text)?;
    match parse_value(text)? {
        Value::Object(map) => Ok(map),
        _ => Err(fail("top level must be an object")),
    }
}

fn member<'n>(obj: &'n Node, key: &str) -> Option<&'n Member> {
    // JSON.parse uses the last occurrence of a duplicate key.
    obj.members.iter().rev().find(|m| m.key == key)
}

fn lookup<'n>(root: &'n Node, path: &[String]) -> Option<&'n Node> {
    let mut node = root;
    for key in path {
        if node.kind != Kind::Object {
            return None;
        }
        node = &member(node, key)?.value;
    }
    Some(node)
}

pub fn get_member(text: &str, path: &[String]) -> Result<Option<Value>, CoreError> {
    let root = parse_root(text)?;
    match lookup(&root, path) {
        Some(node) => parse_value(&text[node.start..node.end]).map(Some),
        None => Ok(None),
    }
}

pub fn is_empty_object(text: &str, path: &[String]) -> Result<bool, CoreError> {
    let root = parse_root(text)?;
    Ok(lookup(&root, path).is_some_and(|n| n.kind == Kind::Object && n.members.is_empty()))
}

fn line_indent(text: &str, pos: usize) -> &str {
    let start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[start..pos];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn render(value: &Value, indent: &str) -> Result<String, CoreError> {
    let mut value = value.clone();
    normalize(&mut value);
    let json = serde_json::to_string_pretty(&value).map_err(|e| fail(e.to_string()))?;
    Ok(json.replace('\n', &format!("\n{indent}")))
}

pub fn set_member(text: &str, path: &[String], value: &Value) -> Result<String, CoreError> {
    let root = parse_root(text)?;
    let mut obj: &Node = &root;
    if path.is_empty() {
        return Err(fail("member path must not be empty"));
    }
    for (i, key) in path.iter().enumerate() {
        if obj.kind != Kind::Object {
            return Err(fail("parent must be an object"));
        }
        if let Some(found) = member(obj, key) {
            if i < path.len() - 1 {
                obj = &found.value;
                continue;
            }
            return Ok(format!(
                "{}{}{}",
                &text[..found.value.start],
                render(value, line_indent(text, found.key_start))?,
                &text[found.value.end..]
            ));
        }
        let mut nested = value.clone();
        for key in path[i + 1..].iter().rev() {
            let mut map = Map::new();
            map.insert(key.clone(), nested);
            nested = Value::Object(map);
        }
        let first = obj.members.first();
        let indent = match first {
            Some(f) => {
                let line_start = text[..f.key_start].rfind('\n').map_or(0, |i| i + 1);
                let lead = &text[line_start..f.key_start];
                if lead.chars().all(|c| c == ' ' || c == '\t') {
                    lead.to_string()
                } else {
                    format!("{}  ", line_indent(text, obj.start))
                }
            }
            None => format!("{}  ", line_indent(text, obj.start)),
        };
        let entry = format!(
            "{}: {}",
            serde_json::to_string(key).map_err(|e| fail(e.to_string()))?,
            render(&nested, &indent)?
        );
        if first.is_none() {
            return Ok(format!(
                "{}{{\n{indent}{entry}\n{}}}{}",
                &text[..obj.start],
                line_indent(text, obj.start),
                &text[obj.end..]
            ));
        }
        return Ok(format!(
            "{}\n{indent}{entry},{}",
            &text[..obj.start + 1],
            &text[obj.start + 1..]
        ));
    }
    Err(fail("invalid member path"))
}

pub fn remove_member(text: &str, path: &[String]) -> Result<String, CoreError> {
    let root = parse_root(text)?;
    if path.is_empty() {
        return Err(fail("member path must not be empty"));
    }
    let Some(parent) = lookup(&root, &path[..path.len() - 1]) else {
        return Ok(text.to_string());
    };
    if parent.kind != Kind::Object {
        return Ok(text.to_string());
    }
    let Some(target) = member(parent, &path[path.len() - 1]) else {
        return Ok(text.to_string());
    };
    if parent.members.len() == 1 {
        return Ok(format!(
            "{}{{}}{}",
            &text[..parent.start],
            &text[parent.end..]
        ));
    }
    let mut parser = Parser::new(text);
    parser.pos = target.value.end;
    parser.skip()?;
    let (start, end);
    if parser.at(parser.pos) == Some(b',') {
        let newline = text[..target.key_start].rfind('\n');
        start = match newline {
            Some(n)
                if text[n + 1..target.key_start]
                    .chars()
                    .all(|c| c == ' ' || c == '\t') =>
            {
                n
            }
            _ => target.key_start,
        };
        let mut e = parser.pos + 1;
        let line_end = text[e..].find('\n').map(|i| i + e);
        let remainder = &text[e..line_end.unwrap_or(text.len())];
        if remainder.trim_start_matches([' ', '\t']).starts_with("//") {
            e = line_end.unwrap_or(text.len());
        }
        end = e;
    } else {
        let idx = parent
            .members
            .iter()
            .position(|m| std::ptr::eq(m, target))
            .unwrap_or(1);
        start = parent.members[idx.saturating_sub(1)].value.end;
        end = target.value.end;
    }
    Ok(format!("{}{}", &text[..start], &text[end..]))
}
