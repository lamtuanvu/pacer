//! A plugin's text as an agent sees it when a tool is listed (`agentLine` and `cleanSchemaText`,
//! `src/plugins/tool-call.ts`). The manifest check already refused what is not cleaned here: a key, or a
//! string outside these keywords, with such a character, and a schema over 100 levels deep.
use serde_json::Value;

/// `SCHEMA_VALUE_KEYS`, `SCHEMA_NAME_MAPS` and `SCHEMA_TEXT_KEYS` (`tools-protocol.ts`).
const VALUES: [&str; 5] = ["enum", "const", "default", "examples", "$comment"];
const NAMES: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
const TEXTS: [&str; 2] = ["title", "description"];
/// A title or description below this depth is dropped.
const TEXT_DEPTH: usize = 64;

/// One line, with no control, invisible or direction character: nothing here can end the plugin's mark or
/// reorder what follows it.
pub(super) fn agent_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.chars() {
        let space = matches!(c, '\r' | '\n' | '\t');
        if space && !gap {
            out.push(' ');
        }
        gap = space;
        let dropped = matches!(
            c as u32,
            0..=0x1f
                | 0x7f..=0x9f
                | 0x061c
                | 0x200b
                | 0x200e
                | 0x200f
                | 0x2028..=0x202e
                | 0x2060..=0x2064
                | 0x2066..=0x2069
                | 0xfeff
                | 0xe0000..=0xe007f
        );
        if !dropped {
            out.push(c);
        }
    }
    out
}

pub(super) fn clean_schema(mut schema: Value) -> Value {
    clean(&mut schema, 0, false, false);
    schema
}

/// `value`: inside a value keyword, where every string is data an agent reads. `names`: the keys are names.
fn clean(node: &mut Value, depth: usize, value: bool, names: bool) {
    let keyword = !value && !names;
    match node {
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::String(text) if value => *text = agent_line(text),
                    _ => clean(item, depth + 1, value, false),
                }
            }
        }
        Value::Object(map) => {
            if keyword && depth > TEXT_DEPTH {
                map.retain(|key, item| !(TEXTS.contains(&key.as_str()) && item.is_string()));
            }
            for (key, item) in map.iter_mut() {
                let key = key.as_str();
                let in_value = value || (keyword && VALUES.contains(&key));
                match item {
                    Value::String(text) if in_value || (keyword && TEXTS.contains(&key)) => {
                        *text = agent_line(text);
                    }
                    _ => clean(item, depth + 1, in_value, keyword && NAMES.contains(&key)),
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_line_stays_one_line_and_keeps_joiners() {
        assert_eq!(
            agent_line("a\r\n\tb\u{202e}c\u{200e}\u{2028}d\u{1b}[31m\u{200d}é\u{e0041}"),
            "a bcd[31m\u{200d}é"
        );
    }

    #[test]
    fn only_titles_descriptions_and_example_values_change() {
        let dirty = "x\ny\u{200f}";
        let schema = json!({"type": "object", "title": dirty, "pattern": "a\\nb",
            "properties": {"description": {"type": "string", "description": dirty, "default": dirty,
                "enum": [dirty, {"title": [dirty]}]}, "title": {"const": {"k": dirty}}}});
        assert_eq!(
            clean_schema(schema),
            json!({"type": "object", "title": "x y", "pattern": "a\\nb",
                "properties": {"description": {"type": "string", "description": "x y", "default": "x y",
                    "enum": ["x y", {"title": ["x y"]}]}, "title": {"const": {"k": "x y"}}}})
        );
        let mut deep = json!({"description": dirty});
        for _ in 0..=TEXT_DEPTH {
            deep = json!({"not": deep});
        }
        assert!(!clean_schema(deep).to_string().contains("description"));
    }
}
