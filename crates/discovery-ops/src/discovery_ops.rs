//! Native `discovery.set` and `discovery.respond` (`src/api/ops-discovery.ts`,
//! `src/discovery/state.ts`). Both are locked read-modify-writes of
//! `discovery/state.json` followed by a `discovery` config publication.
//!
//! An unreadable or unparsable state file fails closed: discovery is off, every write except
//! `discovery.set` is a `conflict` that names the file, and nothing is overwritten.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    ctx::unix_now,
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub(crate) fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
pub(crate) use crate::policy::SILENCE_LATER_S;
const ACTIONS: &[&str] = &["pair", "later", "ignore", "mute-network"];
fn path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("discovery").join("state.json")
}

/// `readState`: the merged document and whether the file failed closed.
pub(crate) struct State {
    pub(crate) doc: Map<String, Value>,
    pub(crate) corrupt: bool,
}

impl State {
    fn empty() -> Map<String, Value> {
        let Value::Object(doc) = json!({"rev":0,"networksRev":0,"enabled":true,"networks":{},"silenced":{},"seen":{},"prompts":[]})
        else {
            unreachable!("object literal")
        };
        doc
    }

    pub(crate) fn object(&self, key: &str) -> Option<&Map<String, Value>> {
        self.doc.get(key).and_then(Value::as_object)
    }

    fn settings(&self) -> String {
        serde_json::to_string(&json!([self.doc["enabled"], self.doc["networks"]]))
            .unwrap_or_default()
    }
}

/// `readState`: the merged document (discovery is on by default, ADR 0013: a home with no state file, or a
/// file that does not say otherwise, has it on), or the failed-closed one when the file exists but cannot be
/// read or does not parse, or holds a document of the wrong shape (discovery off, `corrupt`).
pub(crate) fn read_state(ctx: &Ctx) -> State {
    let corrupt = || {
        let mut doc = State::empty();
        doc.insert("enabled".into(), json!(false));
        State { doc, corrupt: true }
    };
    let bytes = match std::fs::read(path(ctx)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return State {
                doc: State::empty(),
                corrupt: false,
            };
        }
        Err(_) => return corrupt(),
    };
    let Ok(Value::Object(raw)) = serde_json::from_slice::<Value>(&bytes) else {
        return corrupt();
    };
    // A document the handlers cannot index is as unusable as one that does not parse.
    let typed = |key: &str, ok: fn(&Value) -> bool| raw.get(key).is_none_or(ok);
    if !typed("rev", Value::is_number)
        || !typed("networksRev", Value::is_number)
        || !["networks", "silenced", "seen"]
            .iter()
            .all(|key| typed(key, Value::is_object))
        || !typed("prompts", Value::is_array)
    {
        return corrupt();
    }
    let mut doc = State::empty();
    for (key, value) in &raw {
        if key != "corrupt" {
            doc.insert(key.clone(), value.clone());
        }
    }
    let enabled = raw.get("enabled") != Some(&Value::Bool(false));
    doc.insert("enabled".into(), json!(enabled));
    State {
        doc,
        corrupt: false,
    }
}

/// A number field as an integer; a missing or non-numeric one is 0.
pub(crate) fn int(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|n| n as i64))
        .unwrap_or(0)
}

/// The path the unreadable-state errors name.
pub(crate) fn state_path(ctx: &Ctx) -> PathBuf {
    path(ctx)
}

/// What a write says while the file is unreadable: it names the file and writes nothing.
pub(crate) fn corrupt_error(ctx: &Ctx) -> CoreError {
    CoreError::new(
        Code::Conflict,
        format!(
            "The discovery state file could not be read: {}",
            path(ctx).display()
        ),
    )
    .hint("Turn discovery on again to start over.")
}

/// `updateState`: locked read-modify-write with the networksRev check.
pub(crate) fn update_state(
    ctx: &Ctx,
    expect: Option<i64>,
    recover: bool,
    change: impl FnOnce(&mut State) -> Result<(), CoreError>,
) -> Result<State, CoreError> {
    with_lock(ctx, "discovery", LockOptions::default(), || {
        let mut state = read_state(ctx);
        if state.corrupt && !recover {
            return Err(corrupt_error(ctx));
        }
        let actual = int(&state.doc["networksRev"]);
        if let Some(expected) = expect
            && actual != expected
        {
            let mut data = Map::new();
            data.insert("expected".into(), json!(expected));
            data.insert("actual".into(), json!(actual));
            return Err(CoreError::new(
                Code::Conflict,
                "Discovery settings changed in another client",
            )
            .hint("Reload and try again.")
            .data(data));
        }
        let before = state.settings();
        change(&mut state)?;
        state.corrupt = false;
        let rev = int(&state.doc["rev"]);
        state.doc.insert("rev".into(), json!(rev + 1));
        if state.settings() != before {
            state.doc.insert("networksRev".into(), json!(actual + 1));
        }
        let mut bytes = serde_json::to_vec_pretty(&state.doc)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        bytes.push(b'\n');
        write_private(&path(ctx), &bytes)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        Ok(state)
    })
    .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
}

/// `z.number().int().nonnegative().safe()`
pub(crate) fn expect_rev(value: &Value, issues: &mut Vec<String>) -> Option<i64> {
    let Some(n) = value.as_f64() else {
        issues.push(format!(
            "expect_rev: Invalid input: expected number, received {}",
            type_name(value)
        ));
        return None;
    };
    if n.fract() != 0.0 {
        issues.push("expect_rev: Invalid input: expected int, received number".into());
        return None;
    }
    let before = issues.len();
    let safe = |issues: &mut Vec<String>| {
        if n > MAX_SAFE {
            issues.push("expect_rev: Too big: expected int to be <=9007199254740991".into());
        }
        if n < -MAX_SAFE {
            issues.push("expect_rev: Too small: expected int to be >=-9007199254740991".into());
        }
    };
    safe(issues);
    if n < 0.0 {
        issues.push("expect_rev: Too small: expected number to be >=0".into());
    }
    safe(issues);
    (issues.len() == before).then_some(n as i64)
}

pub(crate) fn object(params: &Value) -> Result<Map<String, Value>, CoreError> {
    match params {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        other => Err(invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(other)
        ))),
    }
}

pub(crate) fn authorize(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|token| !token.is_empty())
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    Ok(())
}

pub(crate) fn done(issues: Vec<String>) -> Result<(), CoreError> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(invalid(issues.join("; ")))
    }
}

pub fn discovery_set(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        let p = object(&params)?;
        let mut issues = Vec::new();
        let enabled = match p.get("enabled") {
            Some(Value::Bool(b)) => Some(*b),
            other => {
                issues.push(format!(
                    "enabled: Invalid input: expected boolean, received {}",
                    other.map_or("undefined", type_name)
                ));
                None
            }
        };
        let expect = p.get("expect_rev").and_then(|v| expect_rev(v, &mut issues));
        done(issues)?;
        let enabled = enabled.unwrap_or_default();
        let state = update_state(ctx, expect, true, |s| {
            s.doc.insert("enabled".into(), json!(enabled));
            Ok(())
        })?;
        Ok(json!({
            "enabled": state.doc["enabled"],
            "rev": state.doc["rev"],
            "networksRev": state.doc["networksRev"],
        }))
    })
}

/// `pair` hands the machine over to the first plugin that contributes `pairing`, through the
/// installed [`PairingHandler`]; `later`, `ignore` and `mute-network` write the state.
pub fn discovery_respond(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { respond(ctx, params, crate::handover::pairing_handler()).await })
}

/// `discovery.respond` with an explicit handler (none: pairing is unavailable; `pacer serve` always installs one).
pub async fn respond(
    ctx: &Ctx,
    params: Value,
    handler: Option<std::sync::Arc<dyn crate::handover::PairingHandler>>,
) -> Result<Value, CoreError> {
    authorize(ctx)?;
    let p = object(&params)?;
    let mut issues = Vec::new();
    let id = match p.get("discoveryId") {
        Some(Value::String(id)) if crate::policy::is_discovery_id(id) => Some(id.clone()),
        Some(Value::String(_)) => {
            issues.push("discoveryId: Invalid string: must match pattern /^[a-z2-7]{26}$/".into());
            None
        }
        other => {
            issues.push(format!(
                "discoveryId: Invalid input: expected string, received {}",
                other.map_or("undefined", type_name)
            ));
            None
        }
    };
    let action = match p.get("action").and_then(Value::as_str) {
        Some(action) if ACTIONS.contains(&action) => Some(action.to_owned()),
        _ => {
            issues.push(
                "action: Invalid option: expected one of \"pair\"|\"later\"|\"ignore\"|\"mute-network\""
                    .into(),
            );
            None
        }
    };
    done(issues)?;
    let (id, action) = (id.unwrap_or_default(), action.unwrap_or_default());
    let state = read_state(ctx);
    let seen = match state.object("seen").and_then(|seen| seen.get(&id)) {
        Some(Value::Object(seen)) => seen.clone(),
        _ => {
            return Err(CoreError::new(
                Code::NotFound,
                "That machine is no longer in the list.",
            ));
        }
    };
    if action == "pair" {
        let pairing = crate::handover::pair(ctx, &id, &seen, handler).await?;
        return Ok(json!({"ok": true, "pairing": pairing}));
    }
    let now = unix_now().floor() as i64;
    update_state(ctx, None, false, |s| {
        match action.as_str() {
            "later" | "ignore" => {
                let value = if action == "later" {
                    json!(now + SILENCE_LATER_S)
                } else {
                    json!("forever")
                };
                if let Some(silenced) = s.doc.get_mut("silenced").and_then(Value::as_object_mut) {
                    silenced.insert(id.clone(), value);
                }
            }
            _ => {
                let network = seen
                    .get("network")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(Value::Object(entry)) = s
                    .doc
                    .get_mut("networks")
                    .and_then(|networks| networks.get_mut(network))
                {
                    entry.insert("muted".into(), json!(true));
                }
            }
        }
        Ok(())
    })?;
    Ok(json!({"ok": true}))
}

#[cfg(test)]
mod tests;
