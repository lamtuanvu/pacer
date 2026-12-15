//! Native `attention.dismiss` and `attention.snooze` (`src/core/attention.ts`,
//! `src/attention/store.ts`): the raised items come from the read model over
//! the snapshot probe bridge, and the `state/attention.json` transaction is
//! Rust's.
//!
//! Stays forwarded: workflow-run items other than person questions (only
//! TypeScript derives them), dismissing a task item (it also dismisses the task),
//! an unloadable strategy (TypeScript raises from a reduced input), and a store
//! file or entry the TypeScript transaction would throw on.
#![allow(clippy::result_large_err)]
use crate::snapshot_get_ops::{local_zone, model, parse_snapshot_parts};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use pacer_read_model::{SnapshotInput, StatusInput, js};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// The kinds of attention item a task derives (`TASK_IDENTITIES`); these are raised, dismissed
/// and snoozed natively whichever mode the service runs in.
const TASK_KINDS: &[&str] = &[
    "question",
    "review",
    "failed",
    "limit",
    "stuck",
    "stalled",
    "message",
    "prompt_wait",
];

/// Items only `src/workflow/attention.ts` derives. Person questions
/// (`question:q_`) are composed natively too.
fn workflow_kind(kind: &str) -> bool {
    matches!(
        kind,
        "run_review"
            | "orchestrator_failed"
            | "step_failed"
            | "unresolved_wake"
            | "publish_hold"
            | "missing_tool"
    ) || kind.starts_with("budget_")
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("state").join("attention.json")
}

/// What `readJson(path) ?? {}` yields for `state/attention.json`, by how the transaction can
/// index it: an object, an array (properties set on it never serialize), or another value
/// (a string, number or boolean, which strict-mode assignment refuses).
enum Root {
    Map(Map<String, Value>),
    Array,
    Other,
}

fn read_root(ctx: &Ctx) -> Root {
    let Ok(bytes) = std::fs::read(path(ctx)) else {
        return Root::Map(Map::new());
    };
    match serde_json::from_str(&String::from_utf8_lossy(&bytes)) {
        Err(_) | Ok(Value::Null) => Root::Map(Map::new()),
        Ok(Value::Object(store)) => Root::Map(store),
        Ok(Value::Array(_)) => Root::Array,
        Ok(_) => Root::Other,
    }
}

/// JavaScript truthiness of a stored entry.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `store[id]?.dismissedSince === store[id]?.since && store[id]`: a non-object entry has neither
/// property, so any truthy one counts as dismissed.
fn entry_dismissed(entry: Option<&Value>) -> bool {
    entry.is_some_and(|entry| match entry {
        Value::Object(map) => strict_equal(map.get("dismissedSince"), map.get("since")),
        other => truthy(other),
    })
}

/// Whether dismissing `id` runs the task dismissal (`onDismiss` in `dismissItem`): the entry is
/// one the transaction can write and is not dismissed yet.
fn dismissal_fires(ctx: &Ctx, id: &str) -> bool {
    match read_root(ctx) {
        Root::Other => false,
        Root::Array => true,
        Root::Map(store) => match store.get(id) {
            None | Some(Value::Null) => true,
            Some(Value::Object(entry)) => {
                !strict_equal(entry.get("dismissedSince"), entry.get("since"))
            }
            Some(_) => false,
        },
    }
}

/// The one case of `attention.dismiss`/`snooze` that stays with the TypeScript core, and only
/// with the core on (S1.15 step 7): an item no task derives. Workflow items and the machine,
/// session, setup, executor, account and desktop-update items come from the core's snapshot
/// parts, which the native service does not raise; the core owns them and answers for them.
/// Every task-derived item is answered here with the core on or off, and with the core off the
/// native workflow engine raises the workflow items, so nothing forwards.
pub fn attention_stays_forwarded(_ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off()
        || !matches!(op, "attention.dismiss" | "attention.snooze")
    {
        return false;
    }
    let id = params.get("id").and_then(Value::as_str).unwrap_or("");
    !TASK_KINDS.contains(&id.split(':').next().unwrap_or(""))
}

fn authorize(ctx: &Ctx) -> Result<(), CoreError> {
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

/// `z.object({id: z.string().min(1).max(256), for?: z.enum(...)})`
fn parse(params: &Value, snooze: bool) -> Result<(String, &'static str), CoreError> {
    let empty = Map::new();
    let p = match params {
        Value::Null => &empty,
        Value::Object(map) => map,
        other => {
            return Err(invalid(format!(
                "params: Invalid input: expected object, received {}",
                type_name(other)
            )));
        }
    };
    let mut issues = Vec::new();
    let id = match p.get("id") {
        Some(Value::String(id)) => {
            let units = id.encode_utf16().count();
            if units < 1 {
                issues.push("id: Too small: expected string to have >=1 characters".to_owned());
            } else if units > 256 {
                issues.push("id: Too big: expected string to have <=256 characters".to_owned());
            }
            id.clone()
        }
        other => {
            issues.push(format!(
                "id: Invalid input: expected string, received {}",
                other.map_or("undefined", type_name)
            ));
            String::new()
        }
    };
    let duration = if snooze {
        match p.get("for").and_then(Value::as_str) {
            Some("1h") => "1h",
            Some("4h") => "4h",
            Some("1d") => "1d",
            _ => {
                issues.push(r#"for: Invalid option: expected one of "1h"|"4h"|"1d""#.to_owned());
                ""
            }
        }
    } else {
        ""
    };
    if issues.is_empty() {
        Ok((id, duration))
    } else {
        Err(invalid(issues.join("; ")))
    }
}

/// `raisedItems`: the attention items before the store hides dismissed and snoozed ones.
async fn raised(ctx: &Ctx, parts: OpFuture<'_>) -> Result<Vec<Value>, CoreError> {
    let bridge = parse_snapshot_parts(parts.await?)?;
    if let StatusInput::Failure(message) = &bridge.status {
        return Err(CoreError::new(Code::Internal, message.clone()));
    }
    let alive_pids = bridge.alive_pids;
    let alive = move |pid: i64| alive_pids.contains(&pid);
    let input = SnapshotInput::new(&bridge.probes, bridge.status);
    let result = model()
        .lock()
        .map_err(|_| CoreError::new(Code::Internal, "read model lock poisoned"))?
        .snapshot(ctx, input, local_zone(ctx), &alive)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let mut raised = result.raised;
    raised.extend(crate::snapshot_get_ops::workflow_attention(ctx)?);
    Ok(raised)
}

/// JavaScript `===` between two possibly absent JSON values.
fn strict_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(Value::Array(_) | Value::Object(_)), _)
        | (_, Some(Value::Array(_) | Value::Object(_))) => false,
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The locked read-modify-write of `state/attention.json`; writes only a changed store.
fn transaction(
    ctx: &Ctx,
    id: &str,
    items: &[Value],
    allow_dismissed: bool,
    change: impl FnOnce(&mut Map<String, Value>),
) -> Result<(), CoreError> {
    if pacer_lifecycle::attention::is_review_gate(id) {
        return Err(CoreError::new(
            Code::NotAllowed,
            pacer_lifecycle::attention::REVIEW_GATE_STAYS,
        ));
    }
    with_lock(ctx, "attention", LockOptions::default(), || {
        let known = items.iter().any(|item| item["id"] == id);
        // An unwritable property: TypeScript's strict-mode assignment on a primitive throws.
        let refused =
            || CoreError::new(Code::Internal, "Attempted to assign to readonly property.");
        let mut store = match read_root(ctx) {
            Root::Map(store) => store,
            // Properties set on an array never serialize: the change is computed and dropped.
            Root::Array => {
                if !known {
                    return Err(unknown(id));
                }
                let mut scratch = Map::new();
                change(&mut scratch);
                return Ok(());
            }
            Root::Other => {
                return Err(if known { refused() } else { unknown(id) });
            }
        };
        let before = js::stringify(&Value::Object(store.clone()));
        if !known && !(allow_dismissed && entry_dismissed(store.get(id))) {
            return Err(unknown(id));
        }
        // `store[id] ??= {since}`: an absent or null entry is replaced.
        if store.get(id).is_none_or(Value::is_null) {
            store.insert(id.to_owned(), json!({"since": js::number(ctx.now)}));
        }
        match store.get_mut(id) {
            Some(Value::Object(entry)) => change(entry),
            // An array entry takes the properties without serializing them.
            Some(Value::Array(_)) => {}
            _ => return Err(refused()),
        }
        let after = js::stringify(&Value::Object(store));
        if before != after {
            write_private(&path(ctx), after.as_bytes())
                .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        }
        Ok(())
    })
    .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
}

/// With the core on, an `attention.dismiss`/`snooze` whose item the native raise cannot find goes
/// to the core instead (S1-X8): the core may raise it from session, status or workflow parts the
/// native service does not see. Nothing has been written when this error is returned.
pub fn unknown_item_falls_back(op: &str, error: &CoreError) -> bool {
    !pacer_foundation::core_off::is_off()
        && matches!(op, "attention.dismiss" | "attention.snooze")
        && error.code == Code::UnknownTask
        && error.message.starts_with("unknown attention item ")
}

fn unknown(id: &str) -> CoreError {
    CoreError::new(
        Code::UnknownTask,
        format!("unknown attention item \"{id}\""),
    )
}

pub fn attention_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async move {
        Err(CoreError::new(
            Code::Unavailable,
            "attention operations require the snapshot probe bridge",
        ))
    })
}

pub async fn attention_dismiss(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    authorize(ctx)?;
    let (id, _) = parse(&params, false)?;
    let items = raised(ctx, parts).await?;
    transaction(ctx, &id, &items, true, |entry| {
        match entry.get("since").cloned() {
            Some(since) => {
                entry.insert("dismissedSince".into(), since);
            }
            None => {
                entry.shift_remove("dismissedSince");
            }
        }
    })?;
    Ok(json!({"dismissed": true}))
}

pub async fn attention_snooze(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    authorize(ctx)?;
    let (id, duration) = parse(&params, true)?;
    let items = raised(ctx, parts).await?;
    let seconds = match duration {
        "1h" => 3600.0,
        "4h" => 14400.0,
        _ => 86400.0,
    };
    let until = js::number(ctx.now + seconds);
    let value = until.clone();
    transaction(ctx, &id, &items, false, |entry| {
        entry.insert("snoozedUntil".into(), value);
    })?;
    Ok(json!({"until": until}))
}

/// The probe parts a service with no core can give: no sessions, no setup, machine, service or
/// desktop-update items, and a neutral status. The items it raises are the task-derived ones; the
/// rest comes with the native snapshot (S1.15).
pub fn core_off_parts(ctx: &Ctx) -> Value {
    json!({
        "revision": "", "active": [], "alivePids": [],
        "setup": {"open": 0, "items": []}, "policy": {}, "machine": {},
        "service": {}, "desktopUpdates": [],
        "serviceInstalled": false, "canPair": false,
        "status": {"generatedAt": ctx.now, "strategy": "", "planner": "", "mode": "normal",
            "disabled": false, "calendarPace": false, "providers": [],
            "executors": {"ranked": [], "excluded": []}},
    })
}

/// `attention.dismiss` and `attention.snooze` with the core off. Dismissing the item of a task
/// also dismisses the task, as `src/core/attention.ts` does.
pub async fn attention_core_off(ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
    let parts = || -> OpFuture<'_> {
        let value = core_off_parts(ctx);
        Box::pin(async move { Ok(value) })
    };
    if op == "attention.snooze" {
        return attention_snooze(ctx, params, parts()).await;
    }
    authorize(ctx)?;
    let (id, _) = parse(&params, false)?;
    let items = raised(ctx, parts()).await?;
    let kind = id.split(':').next().unwrap_or("");
    let task = items
        .iter()
        .find(|item| item["id"] == id)
        .and_then(|item| item["taskId"].as_str())
        .filter(|_| !workflow_kind(kind))
        .map(str::to_owned);
    // TypeScript dismisses the task inside the transaction, before `dismissedSince` is set, and
    // only when the item is not dismissed yet: a refusal leaves the store untouched.
    if let Some(task) = task
        && !pacer_lifecycle::attention::is_review_gate(&id)
        && dismissal_fires(ctx, &id)
    {
        crate::task_dismiss_ops::task_dismiss(ctx, json!({"ids": [task]})).await?;
    }
    transaction(ctx, &id, &items, true, |entry| {
        match entry.get("since").cloned() {
            Some(since) => {
                entry.insert("dismissedSince".into(), since);
            }
            None => {
                entry.shift_remove("dismissedSince");
            }
        }
    })?;
    Ok(json!({"dismissed": true}))
}

#[cfg(test)]
mod tests;
