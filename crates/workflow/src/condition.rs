//! The condition language for edge `when` clauses (`src/workflow/condition.ts`): a small
//! recursive-descent parser over and/or/not, equality, ordering, membership, literals and
//! paths rooted at `result` or `brief`.
//!
//! Evaluation never throws: a missing field or a mismatched comparison is false, so a
//! malformed result can never break a run's advancing. Positions in error text count
//! UTF-16 code units, as the TypeScript source does.
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum CondValue {
    Path(Vec<String>),
    Str(String),
    Num(f64),
    Bool(bool),
    List(Vec<CondValue>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CondAst {
    Or(Vec<CondAst>),
    And(Vec<CondAst>),
    Not(Box<CondAst>),
    Cmp {
        op: CmpOp,
        left: CondValue,
        right: CondValue,
    },
    Truthy(CondValue),
}

/// What a condition reads: the step's result (absent when it has none) and the brief.
pub struct CondScope<'a> {
    pub result: Option<&'a Value>,
    pub brief: &'a str,
}

#[derive(Clone, Debug)]
enum Tok {
    Path(String),
    Str(String),
    Num(f64, String),
    Kw(&'static str),
    Op(&'static str),
}

struct Token {
    tok: Tok,
    pos: usize,
}

impl Token {
    fn text(&self) -> String {
        match &self.tok {
            Tok::Path(s) | Tok::Str(s) => s.clone(),
            Tok::Num(_, text) => text.clone(),
            Tok::Kw(s) | Tok::Op(s) => (*s).to_owned(),
        }
    }
}

const KEYWORDS: [&str; 6] = ["and", "or", "not", "in", "true", "false"];
const OPS2: [&str; 4] = ["==", "!=", "<=", ">="];
const OPS1: [&str; 7] = ["(", ")", "[", "]", ",", "<", ">"];
const CMP_OPS: [&str; 6] = ["==", "!=", "<", "<=", ">", ">="];
/// A deeper expression would overflow the TypeScript parser's stack.
const MAX_DEPTH: usize = 1000;

type Fail = String;

fn text_of(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn is_digit(c: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&c)
}
fn is_ident_start(c: u16) -> bool {
    c == u16::from(b'_')
        || (u16::from(b'a')..=u16::from(b'z')).contains(&c)
        || (u16::from(b'A')..=u16::from(b'Z')).contains(&c)
}
fn is_ident(c: u16) -> bool {
    is_ident_start(c) || is_digit(c)
}

fn static_of(set: &[&'static str], text: &str) -> Option<&'static str> {
    set.iter().copied().find(|s| *s == text)
}

fn lex(src: &[u16]) -> Result<Vec<Token>, Fail> {
    let mut toks = Vec::new();
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if matches!(c, 0x20 | 0x09 | 0x0a | 0x0d) {
            i += 1;
            continue;
        }
        if c == u16::from(b'\'') || c == u16::from(b'"') {
            let Some(end) = src[i + 1..].iter().position(|u| *u == c) else {
                return Err(format!("unterminated string at position {i}"));
            };
            let end = i + 1 + end;
            toks.push(Token {
                tok: Tok::Str(text_of(&src[i + 1..end])),
                pos: i,
            });
            i = end + 1;
            continue;
        }
        if is_digit(c) || (c == u16::from(b'-') && src.get(i + 1).is_some_and(|n| is_digit(*n))) {
            let mut j = i;
            if src[j] == u16::from(b'-') {
                j += 1;
            }
            while j < src.len() && is_digit(src[j]) {
                j += 1;
            }
            if src.get(j) == Some(&u16::from(b'.')) && src.get(j + 1).is_some_and(|n| is_digit(*n))
            {
                j += 1;
                while j < src.len() && is_digit(src[j]) {
                    j += 1;
                }
            }
            let text = text_of(&src[i..j]);
            toks.push(Token {
                tok: Tok::Num(text.parse::<f64>().unwrap_or(f64::NAN), text),
                pos: i,
            });
            i = j;
            continue;
        }
        if is_ident_start(c) {
            let mut j = i;
            loop {
                while j < src.len() && is_ident(src[j]) {
                    j += 1;
                }
                if src.get(j) == Some(&u16::from(b'.'))
                    && src.get(j + 1).is_some_and(|n| is_ident_start(*n))
                {
                    j += 1;
                    continue;
                }
                break;
            }
            let text = text_of(&src[i..j]);
            let root = text.split('.').next().unwrap_or("");
            if text.contains('.') {
                if root != "result" && root != "brief" {
                    return Err(format!("unknown path root '{root}' at position {i}"));
                }
                toks.push(Token {
                    tok: Tok::Path(text),
                    pos: i,
                });
            } else if let Some(kw) = static_of(&KEYWORDS, &text) {
                toks.push(Token {
                    tok: Tok::Kw(kw),
                    pos: i,
                });
            } else if root == "result" || root == "brief" {
                toks.push(Token {
                    tok: Tok::Path(text),
                    pos: i,
                });
            } else {
                return Err(format!("unknown path root '{root}' at position {i}"));
            }
            i = j;
            continue;
        }
        if i + 1 < src.len()
            && let Some(op) = static_of(&OPS2, &text_of(&src[i..i + 2]))
        {
            toks.push(Token {
                tok: Tok::Op(op),
                pos: i,
            });
            i += 2;
            continue;
        }
        if let Some(op) = static_of(&OPS1, &text_of(&src[i..=i])) {
            toks.push(Token {
                tok: Tok::Op(op),
                pos: i,
            });
            i += 1;
            continue;
        }
        return Err(format!(
            "unexpected character '{}' at position {i}",
            text_of(&src[i..=i])
        ));
    }
    Ok(toks)
}

struct Parser {
    len: usize,
    toks: Vec<Token>,
    i: usize,
    depth: usize,
}

impl Parser {
    fn parse(&mut self) -> Result<CondAst, Fail> {
        let ast = self.expr()?;
        if let Some(extra) = self.toks.get(self.i) {
            return Err(format!(
                "unexpected '{}' at position {}",
                extra.text(),
                extra.pos
            ));
        }
        Ok(ast)
    }

    fn enter(&mut self) -> Result<(), Fail> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("Maximum call stack size exceeded at position 0".into());
        }
        Ok(())
    }

    fn expr(&mut self) -> Result<CondAst, Fail> {
        let first = self.and()?;
        if !self.at_kw("or") {
            return Ok(first);
        }
        let mut terms = vec![first];
        while self.at_kw("or") {
            self.i += 1;
            terms.push(self.and()?);
        }
        Ok(CondAst::Or(terms))
    }

    fn and(&mut self) -> Result<CondAst, Fail> {
        let first = self.unary()?;
        if !self.at_kw("and") {
            return Ok(first);
        }
        let mut terms = vec![first];
        while self.at_kw("and") {
            self.i += 1;
            terms.push(self.unary()?);
        }
        Ok(CondAst::And(terms))
    }

    fn unary(&mut self) -> Result<CondAst, Fail> {
        self.enter()?;
        let result = self.unary_inner();
        self.depth -= 1;
        result
    }

    fn unary_inner(&mut self) -> Result<CondAst, Fail> {
        if self.at_kw("not") {
            self.i += 1;
            return Ok(CondAst::Not(Box::new(self.unary()?)));
        }
        if self.at_op("(") {
            self.i += 1;
            let inner = self.expr()?;
            if !self.at_op(")") {
                let pos = self.toks.get(self.i).map_or(self.len, |t| t.pos);
                return Err(format!("expected ')' at position {pos}"));
            }
            self.i += 1;
            return Ok(inner);
        }
        self.cmp()
    }

    fn cmp(&mut self) -> Result<CondAst, Fail> {
        let left = self.value()?;
        let op = match self.toks.get(self.i).map(|t| &t.tok) {
            Some(Tok::Op(op)) if CMP_OPS.contains(op) => Some(*op),
            Some(Tok::Kw("in")) => Some("in"),
            _ => None,
        };
        let Some(op) = op else {
            return Ok(CondAst::Truthy(left));
        };
        self.i += 1;
        let right = self.value()?;
        let op = match op {
            "==" => CmpOp::Eq,
            "!=" => CmpOp::Ne,
            "<" => CmpOp::Lt,
            "<=" => CmpOp::Le,
            ">" => CmpOp::Gt,
            ">=" => CmpOp::Ge,
            _ => CmpOp::In,
        };
        Ok(CondAst::Cmp { op, left, right })
    }

    fn value(&mut self) -> Result<CondValue, Fail> {
        self.enter()?;
        let result = self.value_inner();
        self.depth -= 1;
        result
    }

    fn value_inner(&mut self) -> Result<CondValue, Fail> {
        let Some(token) = self.toks.get(self.i) else {
            return Err(format!("expected a value at position {}", self.len));
        };
        let (tok, pos) = (token.tok.clone(), token.pos);
        self.i += 1;
        match tok {
            Tok::Path(text) => Ok(CondValue::Path(
                text.split('.').map(str::to_owned).collect(),
            )),
            Tok::Str(value) => Ok(CondValue::Str(value)),
            Tok::Num(value, _) => Ok(CondValue::Num(value)),
            Tok::Kw("true") => Ok(CondValue::Bool(true)),
            Tok::Kw("false") => Ok(CondValue::Bool(false)),
            Tok::Op("[") => {
                let mut items = Vec::new();
                if self.at_op("]") {
                    self.i += 1;
                    return Ok(CondValue::List(items));
                }
                loop {
                    items.push(self.value()?);
                    if self.at_op(",") {
                        self.i += 1;
                        continue;
                    }
                    if self.at_op("]") {
                        self.i += 1;
                        return Ok(CondValue::List(items));
                    }
                    let at = self.toks.get(self.i).map_or(self.len, |t| t.pos);
                    return Err(format!("expected ',' or ']' at position {at}"));
                }
            }
            _ => Err(format!("expected a value at position {pos}")),
        }
    }

    fn at_kw(&self, word: &str) -> bool {
        matches!(self.toks.get(self.i), Some(Token { tok: Tok::Kw(k), .. }) if *k == word)
    }

    fn at_op(&self, op: &str) -> bool {
        matches!(self.toks.get(self.i), Some(Token { tok: Tok::Op(o), .. }) if *o == op)
    }
}

/// `parseCondition`: the tree, or the error text with its UTF-16 position.
pub fn parse_condition(src: &str) -> Result<CondAst, String> {
    let units: Vec<u16> = src.encode_utf16().collect();
    let toks = lex(&units)?;
    Parser {
        len: units.len(),
        toks,
        i: 0,
        depth: 0,
    }
    .parse()
}

/// A resolved operand. Arrays and objects keep their identity: `===` on two of them is true
/// only for the same value in the scope.
enum Resolved<'a> {
    Missing,
    Null,
    Bool(bool),
    Num(f64),
    Str(&'a str),
    Owned(String),
    Node(&'a Value),
    List(Vec<Resolved<'a>>),
}

fn from_json(value: &Value) -> Resolved<'_> {
    match value {
        Value::Null => Resolved::Null,
        Value::Bool(b) => Resolved::Bool(*b),
        Value::Number(n) => Resolved::Num(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => Resolved::Str(s),
        other => Resolved::Node(other),
    }
}

fn resolve<'a>(value: &CondValue, scope: &CondScope<'a>) -> Resolved<'a> {
    match value {
        CondValue::Str(s) => Resolved::Owned(s.clone()),
        CondValue::Num(n) => Resolved::Num(*n),
        CondValue::Bool(b) => Resolved::Bool(*b),
        CondValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match resolve(item, scope) {
                    Resolved::Missing => return Resolved::Missing,
                    other => out.push(other),
                }
            }
            Resolved::List(out)
        }
        CondValue::Path(segments) => {
            let (root, rest) = (segments[0].as_str(), &segments[1..]);
            if root == "brief" {
                return if rest.is_empty() {
                    Resolved::Str(scope.brief)
                } else {
                    Resolved::Missing
                };
            }
            let Some(mut cur) = scope.result else {
                return Resolved::Missing;
            };
            let mut length: Option<f64> = None;
            for seg in rest {
                if length.is_some() {
                    return Resolved::Missing;
                }
                match cur {
                    // Own properties only: an array has `length` and nothing a path can name.
                    Value::Array(items) if seg == "length" => length = Some(items.len() as f64),
                    Value::Object(map) => match map.get(seg) {
                        Some(next) => cur = next,
                        None => return Resolved::Missing,
                    },
                    _ => return Resolved::Missing,
                }
            }
            match length {
                Some(n) => Resolved::Num(n),
                None => from_json(cur),
            }
        }
    }
}

fn equal(a: &Resolved<'_>, b: &Resolved<'_>) -> bool {
    use Resolved::{Bool, Null, Num, Owned, Str};
    let text = |r: &Resolved<'_>| -> Option<String> {
        match r {
            Str(s) => Some((*s).to_owned()),
            Owned(s) => Some(s.clone()),
            _ => None,
        }
    };
    match (a, b) {
        (Null, Null) => true,
        (Bool(x), Bool(y)) => x == y,
        (Num(x), Num(y)) => x == y,
        (Resolved::Node(x), Resolved::Node(y)) => std::ptr::eq(*x, *y),
        _ => match (text(a), text(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    }
}

fn truthy(r: &Resolved<'_>) -> bool {
    match r {
        Resolved::Missing | Resolved::Null => false,
        Resolved::Bool(b) => *b,
        Resolved::Num(n) => *n != 0.0 && !n.is_nan(),
        Resolved::Str(s) => !s.is_empty(),
        Resolved::Owned(s) => !s.is_empty(),
        Resolved::Node(_) | Resolved::List(_) => true,
    }
}

fn eval_ast(ast: &CondAst, scope: &CondScope<'_>) -> bool {
    match ast {
        CondAst::Or(terms) => terms.iter().any(|t| eval_ast(t, scope)),
        CondAst::And(terms) => terms.iter().all(|t| eval_ast(t, scope)),
        CondAst::Not(term) => !eval_ast(term, scope),
        CondAst::Truthy(value) => truthy(&resolve(value, scope)),
        CondAst::Cmp { op, left, right } => {
            let (l, r) = (resolve(left, scope), resolve(right, scope));
            if matches!(l, Resolved::Missing) || matches!(r, Resolved::Missing) {
                return false;
            }
            match op {
                CmpOp::Eq => equal(&l, &r),
                CmpOp::Ne => !equal(&l, &r),
                CmpOp::In => match &r {
                    Resolved::List(items) => items.iter().any(|item| equal(&l, item)),
                    Resolved::Node(Value::Array(items)) => {
                        items.iter().any(|item| equal(&l, &from_json(item)))
                    }
                    _ => false,
                },
                _ => ordered(*op, &l, &r),
            }
        }
    }
}

fn as_text<'a>(r: &'a Resolved<'a>) -> Option<&'a str> {
    match r {
        Resolved::Str(s) => Some(s),
        Resolved::Owned(s) => Some(s),
        _ => None,
    }
}

/// `<`, `<=`, `>`, `>=`: two finite numbers or two strings (compared by UTF-16 code unit).
fn ordered(op: CmpOp, l: &Resolved<'_>, r: &Resolved<'_>) -> bool {
    let ordering = match (l, r) {
        (Resolved::Num(a), Resolved::Num(b)) if a.is_finite() && b.is_finite() => a.partial_cmp(b),
        _ => match (as_text(l), as_text(r)) {
            (Some(a), Some(b)) => Some(a.encode_utf16().cmp(b.encode_utf16())),
            _ => None,
        },
    };
    use std::cmp::Ordering::{Equal, Greater, Less};
    matches!(
        (ordering, op),
        (Some(Less), CmpOp::Lt | CmpOp::Le)
            | (Some(Equal), CmpOp::Le | CmpOp::Ge)
            | (Some(Greater), CmpOp::Gt | CmpOp::Ge)
    )
}

/// `evalCondition`: never panics and never errors.
pub fn eval_condition(ast: &CondAst, scope: &CondScope<'_>) -> bool {
    eval_ast(ast, scope)
}
