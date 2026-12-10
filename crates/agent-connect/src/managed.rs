//! The projection of a file onto the pieces pacer owns, hashed into `managed.hash` so unrelated
//! edits are never ownership evidence. As `managed-content.ts`.
use crate::jsonc::{get_member, normalize, parse_jsonc};
use crate::undo::UndoOp;
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;

/// `String.prototype.localeCompare` for the ASCII keys of hook entries: letters compare
/// case-insensitively first, lower case sorts before upper case on a tie.
fn locale_cmp(a: &str, b: &str) -> Ordering {
    let fold = |s: &str| s.to_lowercase();
    fold(a).cmp(&fold(b)).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return if x.is_lowercase() {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
        Ordering::Equal
    })
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| locale_cmp(&a.0, &b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, canonical(v)))
                    .collect(),
            )
        }
        other => other,
    }
}

fn toml_json(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(s) => json!(s),
        toml::Value::Integer(i) => json!(i),
        toml::Value::Float(f) => json!(f),
        toml::Value::Boolean(b) => json!(b),
        toml::Value::Datetime(d) => json!(d.to_string()),
        toml::Value::Array(a) => Value::Array(a.iter().map(toml_json).collect()),
        toml::Value::Table(t) => {
            Value::Object(t.iter().map(|(k, v)| (k.clone(), toml_json(v))).collect())
        }
    }
}

fn invalid(message: &str) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub fn managed_content(text: &str, ops: &[UndoOp]) -> Result<String, CoreError> {
    if ops.is_empty() {
        return Ok(text.to_string());
    }
    let mut pieces = Vec::new();
    for op in ops {
        pieces.push(match op {
            UndoOp::Block { style, .. } => {
                let (open, close) = style.marks();
                let (starts, ends) = (text.matches(open).count(), text.matches(close).count());
                if starts == 0 && ends == 0 {
                    Value::Null
                } else {
                    let (o, c) = (text.find(open), text.find(close));
                    match (o, c) {
                        (Some(o), Some(c)) if starts == 1 && ends == 1 && c >= o => {
                            json!(&text[o..c + close.len()])
                        }
                        _ => return Err(invalid("ambiguous managed block")),
                    }
                }
            }
            UndoOp::JsonKey { key } => parse_jsonc(text)?.get(key).cloned().unwrap_or(Value::Null),
            UndoOp::JsonMember { path, .. } => get_member(text, path)?.unwrap_or(Value::Null),
            UndoOp::TomlTable { table } => {
                let doc: toml::Table = text
                    .parse()
                    .map_err(|e| invalid(&format!("invalid TOML: {e}")))?;
                let mut cur = toml_json(&toml::Value::Table(doc));
                for k in table.split('.') {
                    cur = cur.get(k).cloned().unwrap_or(Value::Null);
                    if cur.is_null() {
                        break;
                    }
                }
                cur
            }
            UndoOp::Hooks {
                format, commands, ..
            } => {
                let doc = parse_jsonc(text)?;
                let mut result = Vec::new();
                if let Some(hooks) = doc.get("hooks").filter(|h| !h.is_null()) {
                    let hooks = hooks.as_object().ok_or_else(|| invalid("invalid hooks"))?;
                    for (event, entries) in hooks {
                        let entries = entries.as_array().ok_or_else(|| invalid("invalid hooks"))?;
                        for entry in entries {
                            let cmd_in = |h: &Value| {
                                h.get("command")
                                    .and_then(Value::as_str)
                                    .is_some_and(|c| commands.iter().any(|x| x == c))
                            };
                            if *format == crate::hookjson::HookFormat::Cursor {
                                if cmd_in(entry) {
                                    result.push(json!({"event": event, "hook": entry}));
                                }
                            } else {
                                let list = entry
                                    .get("hooks")
                                    .and_then(Value::as_array)
                                    .ok_or_else(|| invalid("invalid hook group"))?;
                                let kept: Vec<Value> =
                                    list.iter().filter(|h| cmd_in(h)).cloned().collect();
                                if !kept.is_empty() {
                                    let mut group: Map<String, Value> =
                                        entry.as_object().cloned().unwrap_or_default();
                                    group.insert("hooks".into(), Value::Array(kept));
                                    result.push(json!({"event": event, "group": group}));
                                }
                            }
                        }
                    }
                }
                Value::Array(result)
            }
        });
    }
    let mut value = canonical(Value::Array(pieces));
    normalize(&mut value);
    Ok(pacer_js_json::stringify(&value))
}
