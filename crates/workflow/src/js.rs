//! JavaScript value semantics the TypeScript validator relies on.
use pacer_config::yaml_value::Value as Y;

/// `String(number)`.
pub(crate) fn number_text(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    ryu_js::Buffer::new().format(n).to_owned()
}

/// `text.slice(0, n)`: the first `n` UTF-16 units.
pub(crate) fn utf16_prefix(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// UTF-16 length of a string (`String.prototype.length`).
pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `String(value)` for a parsed YAML value.
pub(crate) fn to_js_string(value: &Y) -> String {
    match value {
        Y::Null => "null".into(),
        Y::Bool(b) => b.to_string(),
        Y::Number(n) => number_text(*n),
        Y::String(s) => s.clone(),
        Y::Array(items) => items
            .iter()
            .map(|item| match item {
                Y::Null => String::new(),
                other => to_js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Y::Object(_) => "[object Object]".into(),
    }
}

/// `JSON.stringify` of a parsed YAML value (non-finite numbers become null; the tree is
/// already in JavaScript key order).
pub fn stringify(value: &Y) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn write(value: &Y, out: &mut String) {
    match value {
        Y::Null => out.push_str("null"),
        Y::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Y::Number(n) if n.is_finite() => out.push_str(&number_text(*n)),
        Y::Number(_) => out.push_str("null"),
        Y::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Y::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        Y::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write(item, out);
            }
            out.push('}');
        }
    }
}
