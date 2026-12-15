//! Output helpers the four verbs share.
use crate::error::CliError;
use serde::Serialize;
use serde_json::{Value, ser::PrettyFormatter};

/// `JSON.stringify(value, null, indent)`.
pub(crate) fn pretty(value: &Value, indent: usize) -> String {
    let spaces = " ".repeat(indent);
    let mut out = Vec::new();
    let formatter = PrettyFormatter::with_indent(spaces.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    if Serialize::serialize(value, &mut serializer).is_err() {
        return value.to_string();
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_string())
}

/// A string field, `""` when absent or not a string.
pub(crate) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

/// JavaScript truthiness of a JSON value.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `Math.round`: halves round up.
pub(crate) fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// An operation that needs the running service (it reads parts only the service holds) answers
/// an in-process call with a bridge message; say how to get an answer.
pub(crate) fn service_hint(mut error: CliError) -> CliError {
    if error.hint.is_none() && error.message.contains("bridge") {
        error.hint = Some("Start pacer serve; this command reads the running service.".into());
    }
    error
}

/// A float that holds a whole number prints as the integer, as JavaScript spells it.
pub(crate) fn whole_numbers(value: &mut Value) {
    match value {
        Value::Number(n) => {
            if let Some(f) = n
                .as_f64()
                .filter(|f| n.is_f64() && f.fract() == 0.0 && f.abs() < 9e15)
            {
                *value = Value::from(f as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(whole_numbers),
        Value::Object(map) => map.values_mut().for_each(whole_numbers),
        _ => {}
    }
}

/// `JSON.stringify(value)` (no indent) or `JSON.stringify(value, null, n)`, with whole numbers
/// spelled as integers.
pub(crate) fn stringify(value: &Value, indent: Option<usize>) -> String {
    let mut value = value.clone();
    whole_numbers(&mut value);
    match indent {
        Some(n) => pretty(&value, n),
        None => value.to_string(),
    }
}
