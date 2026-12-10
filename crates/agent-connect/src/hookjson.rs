//! Hook entries in `settings.json` / `hooks.json` style documents, as `src/install/hookjson.ts`.
use crate::jsonc::{normalize, parse_jsonc};
use pacer_foundation::api::{Code, CoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookFormat {
    Claude,
    Cursor,
}

#[derive(Clone, Debug, Default)]
pub struct HookSpec {
    pub event: String,
    pub matcher: Option<String>,
    pub command: String,
    pub timeout: Option<i64>,
    pub status_message: Option<String>,
}

/// One removed hook, as recorded for undo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemovedHook {
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<Value>,
    pub hook: Value,
}

pub type Doc = Map<String, Value>;

fn bad(message: &str) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn clone_with_hooks(doc: &Doc, fmt: HookFormat) -> Doc {
    let mut result = doc.clone();
    if fmt == HookFormat::Cursor && !result.contains_key("version") {
        result.insert("version".into(), json!(1));
    }
    if result.get("hooks").is_none_or(Value::is_null) {
        result.insert("hooks".into(), json!({}));
    }
    result
}

fn hooks_mut(doc: &mut Doc) -> Result<&mut Map<String, Value>, CoreError> {
    doc.get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| bad("invalid hooks"))
}

fn entries_mut<'a>(
    hooks: &'a mut Map<String, Value>,
    event: &str,
) -> Result<&'a mut Vec<Value>, CoreError> {
    if hooks.get(event).is_none_or(Value::is_null) {
        hooks.insert(event.to_string(), json!([]));
    }
    hooks
        .get_mut(event)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| bad("invalid hooks"))
}

fn command_of(hook: &Value) -> Option<&str> {
    hook.get("command").and_then(Value::as_str)
}

fn new_hook(spec: &HookSpec, fmt: HookFormat) -> Value {
    let mut hook = Map::new();
    hook.insert("command".into(), json!(spec.command));
    if let Some(t) = spec.timeout {
        hook.insert("timeout".into(), json!(t));
    }
    if fmt == HookFormat::Cursor {
        return Value::Object(hook);
    }
    hook.insert("type".into(), json!("command"));
    if let Some(m) = &spec.status_message {
        hook.insert("statusMessage".into(), json!(m));
    }
    let mut group = Map::new();
    if let Some(m) = &spec.matcher {
        group.insert("matcher".into(), json!(m));
    }
    group.insert("hooks".into(), Value::Array(vec![Value::Object(hook)]));
    Value::Object(group)
}

pub fn add_hooks(doc: &Doc, fmt: HookFormat, specs: &[HookSpec]) -> Result<Doc, CoreError> {
    let mut result = clone_with_hooks(doc, fmt);
    for spec in specs {
        let entries = entries_mut(hooks_mut(&mut result)?, &spec.event)?;
        let exists = entries.iter().any(|entry| match fmt {
            HookFormat::Cursor => command_of(entry) == Some(spec.command.as_str()),
            HookFormat::Claude => {
                entry
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hooks| {
                        hooks
                            .iter()
                            .any(|h| command_of(h) == Some(spec.command.as_str()))
                    })
            }
        });
        if !exists {
            entries.push(new_hook(spec, fmt));
        }
    }
    Ok(result)
}

pub fn remove_hooks(
    doc: &Doc,
    fmt: HookFormat,
    matches: &dyn Fn(&str) -> bool,
) -> Result<(Doc, Vec<RemovedHook>), CoreError> {
    let mut result = doc.clone();
    let mut removed = Vec::new();
    let Some(hooks) = result.get_mut("hooks") else {
        return Ok((result, removed));
    };
    if hooks.is_null() {
        return Ok((result, removed));
    }
    let hooks = hooks.as_object_mut().ok_or_else(|| bad("invalid hooks"))?;
    let events: Vec<String> = hooks.keys().cloned().collect();
    for event in events {
        let entries = std::mem::take(
            hooks[&event]
                .as_array_mut()
                .ok_or_else(|| bad("invalid hooks"))?,
        );
        let before = removed.len();
        let mut kept = Vec::new();
        for mut entry in entries {
            if fmt == HookFormat::Cursor {
                if command_of(&entry).is_some_and(matches) {
                    removed.push(RemovedHook {
                        event: event.clone(),
                        matcher: None,
                        hook: entry,
                    });
                } else {
                    kept.push(entry);
                }
                continue;
            }
            let matcher = entry.get("matcher").cloned();
            let Some(list) = entry
                .get_mut("hooks")
                .and_then(Value::as_array_mut)
                .filter(|l| !l.is_empty())
            else {
                kept.push(entry);
                continue;
            };
            let mut left = Vec::new();
            for hook in std::mem::take(list) {
                if command_of(&hook).is_some_and(matches) {
                    removed.push(RemovedHook {
                        event: event.clone(),
                        matcher: matcher.clone(),
                        hook,
                    });
                } else {
                    left.push(hook);
                }
            }
            let empty = left.is_empty();
            *list = left;
            if !empty {
                kept.push(entry);
            }
        }
        if removed.len() > before && kept.is_empty() {
            hooks.shift_remove(&event);
        } else {
            hooks.insert(event, Value::Array(kept));
        }
    }
    Ok((result, removed))
}

pub fn restore_hooks(
    doc: &Doc,
    fmt: HookFormat,
    removed: &[RemovedHook],
) -> Result<Doc, CoreError> {
    let mut result = clone_with_hooks(doc, fmt);
    for item in removed {
        let entries = entries_mut(hooks_mut(&mut result)?, &item.event)?;
        if fmt == HookFormat::Cursor {
            entries.push(item.hook.clone());
        } else {
            let mut group = Map::new();
            if let Some(m) = &item.matcher {
                group.insert("matcher".into(), m.clone());
            }
            group.insert("hooks".into(), Value::Array(vec![item.hook.clone()]));
            entries.push(Value::Object(group));
        }
    }
    Ok(result)
}

fn is_ws_before(command: &str, at: usize) -> bool {
    command[..at]
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace)
}

pub fn is_pacer_hook(command: &str, planner: &str) -> bool {
    if !(command.contains("pacer") || command.contains("cli.ts") || command.contains("cli.js")) {
        return false;
    }
    let mut alts = vec![
        "guard --planner".to_string(),
        "status --hook".to_string(),
        "session-start --planner".to_string(),
    ];
    alts.extend(["session", "stop", "prompt"].map(|k| format!("msg hook {k} --planner")));
    alts.iter().any(|alt| {
        let tail = format!("{alt} {planner}");
        command
            .strip_suffix(&tail)
            .is_some_and(|rest| !rest.is_empty() && is_ws_before(command, rest.len()))
    })
}

/// Keep group and hook indices stable: Codex trust entries refer to both.
pub fn upsert_hooks(
    doc: &Doc,
    fmt: HookFormat,
    specs: &[HookSpec],
    planner: &str,
) -> Result<Doc, CoreError> {
    let mut result = clone_with_hooks(doc, fmt);
    for spec in specs {
        let events = hooks_mut(&mut result)?;
        let mut found = false;
        if let Some(entries) = events.get_mut(&spec.event).and_then(Value::as_array_mut) {
            let mut visit = |hook: &mut Value| {
                if !command_of(hook).is_some_and(|c| is_pacer_hook(c, planner)) {
                    return;
                }
                found = true;
                let Some(map) = hook.as_object_mut() else {
                    return;
                };
                map.insert("command".into(), json!(spec.command));
                match spec.timeout {
                    Some(t) => map.insert("timeout".into(), json!(t)),
                    None => map.shift_remove("timeout"),
                };
                match &spec.status_message {
                    Some(m) => map.insert("statusMessage".into(), json!(m)),
                    None => map.shift_remove("statusMessage"),
                };
            };
            for entry in entries.iter_mut() {
                if fmt == HookFormat::Cursor {
                    visit(entry);
                } else if entry.get("matcher").and_then(Value::as_str) == spec.matcher.as_deref()
                    && entry.get("matcher").is_some() == spec.matcher.is_some()
                    && let Some(list) = entry.get_mut("hooks").and_then(Value::as_array_mut)
                {
                    list.iter_mut().for_each(&mut visit);
                }
            }
        }
        if !found {
            entries_mut(events, &spec.event)?.push(new_hook(spec, fmt));
        }
    }
    Ok(result)
}

fn compact(doc: &Doc) -> String {
    serde_json::to_string(doc).unwrap_or_default()
}

pub fn render_doc(doc: &Doc) -> Result<String, CoreError> {
    let mut value = Value::Object(doc.clone());
    normalize(&mut value);
    Ok(serde_json::to_string_pretty(&value).map_err(|e| bad(&e.to_string()))? + "\n")
}

pub fn edit_hooks_file(
    old: Option<&str>,
    fmt: HookFormat,
    specs: &[HookSpec],
    planner: &str,
) -> Result<String, CoreError> {
    let doc = match old {
        Some(text) if !text.trim().is_empty() => parse_jsonc(text)?,
        _ => Doc::new(),
    };
    let next = upsert_hooks(&doc, fmt, specs, planner)?;
    match old {
        Some(text) if compact(&doc) == compact(&next) => Ok(text.to_string()),
        _ => render_doc(&next),
    }
}
