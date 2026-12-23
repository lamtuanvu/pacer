//! The JavaScript semantics the tools' texts rest on.
use pacer_js_json::{number_string, stringify};
use serde_json::{Map, Value};
use std::cmp::Ordering;

/// A canonical array index: such keys come first in a JavaScript object, in number order.
fn index(key: &str) -> Option<u32> {
    let n = key.parse::<u32>().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

/// `Object.entries`.
pub fn entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut out: Vec<_> = map.iter().collect();
    out.sort_by_key(|(key, _)| index(key).map_or((1, 0), |n| (0, n)));
    out
}

/// `JSON.stringify(value, null, 2)`.
pub fn pretty(value: &Value) -> String {
    fn write(value: &Value, depth: usize, out: &mut String) {
        let line = |out: &mut String, depth: usize| {
            out.push('\n');
            out.push_str(&"  ".repeat(depth));
        };
        match value {
            Value::Array(items) if !items.is_empty() => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, depth + 1);
                    write(item, depth + 1, out);
                }
                line(out, depth);
                out.push(']');
            }
            Value::Object(map) if !map.is_empty() => {
                out.push('{');
                for (i, (key, item)) in entries(map).into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, depth + 1);
                    out.push_str(&stringify(&Value::from(key.as_str())));
                    out.push_str(": ");
                    write(item, depth + 1, out);
                }
                line(out, depth);
                out.push('}');
            }
            _ => out.push_str(&stringify(value)),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

/// `String(value)`; `None` is `undefined`.
pub fn string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Array(items)) => {
            let texts = items.iter().map(|item| match item {
                Value::Null => String::new(),
                item => string(Some(item)),
            });
            texts.collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// String `<` and the default sort: UTF-16 order.
pub fn compare(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `[...new Set(values)].sort((a, b) => a - b)`
pub fn unique(values: &mut Vec<f64>) {
    values.sort_by(f64::total_cmp);
    values.dedup();
}

/// `TextDecoder.decode`: invalid bytes replaced, a byte order mark dropped.
pub fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}
