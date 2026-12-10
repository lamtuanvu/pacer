//! `JSON.stringify(value, null, 2)` for serde values: ECMAScript number text (every number is a
//! binary64), integer-like keys first in ascending order, then the other keys as inserted.
use serde_json::Value;
use std::fmt::Write;

fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < '\u{20}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A canonical array index: no leading zero, below 2^32 - 1.
fn index(key: &str) -> Option<u64> {
    let ok = !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'));
    ok.then(|| key.parse::<u64>().ok())
        .flatten()
        .filter(|n| *n < 4_294_967_295)
}

fn write_value(value: &Value, depth: usize, out: &mut String) {
    let pad = |n: usize, out: &mut String| out.push_str(&"  ".repeat(n));
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n.as_f64().filter(|f| f.is_finite()) {
            Some(f) => out.push_str(&pacer_js_json::number_string(f)),
            None => out.push_str("null"),
        },
        Value::String(s) => quote(s, out),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Array(items) => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                pad(depth + 1, out);
                write_value(item, depth + 1, out);
                out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
            }
            pad(depth, out);
            out.push(']');
        }
        Value::Object(map) if map.is_empty() => out.push_str("{}"),
        Value::Object(map) => {
            let mut indexed: Vec<(u64, &String, &Value)> = map
                .iter()
                .filter_map(|(k, v)| index(k).map(|n| (n, k, v)))
                .collect();
            indexed.sort_by_key(|(n, _, _)| *n);
            let rest = map.iter().filter(|(k, _)| index(k).is_none());
            let all: Vec<(&String, &Value)> = indexed
                .into_iter()
                .map(|(_, k, v)| (k, v))
                .chain(rest)
                .collect();
            out.push_str("{\n");
            for (i, (k, v)) in all.iter().enumerate() {
                pad(depth + 1, out);
                quote(k, out);
                out.push_str(": ");
                write_value(v, depth + 1, out);
                out.push_str(if i + 1 < all.len() { ",\n" } else { "\n" });
            }
            pad(depth, out);
            out.push('}');
        }
    }
}

/// `JSON.stringify(value, null, 2)`.
pub fn pretty(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, 0, &mut out);
    out
}
