//! Native `notifications.test`, `notifications.ack` and `notifications.request`
//! (`src/core/notification-health.ts`, `src/api/ops.ts`).
//!
//! None of them posts a banner: the desktop client does. `notifications.test` and
//! `notifications.request` publish one `notify` or `control` entity to the outbox, aimed at a
//! live desktop client of the registry in `client_ops`, and `notifications.ack` records the
//! desktop's answer in `state/notification-health.json` (mode 0600, under the `notifications`
//! lock, one record). `notifications.health` is the doctor's Notifications check
//! (`pacer_doctor::ops::notifications_health`).
#![allow(clippy::result_large_err)]
use crate::client_ops::{
    LAPSE_S, expected, finish, js_number, number, params_object, read_entries, too_big, too_small,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use pacer_js_json::quoted;
use serde_json::{Map, Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const REQUEST_DEFAULT_WAIT_S: u64 = 20;
const REQUEST_MAX_WAIT_S: u64 = 25;
const POLL: Duration = Duration::from_millis(500);
const ID_MAX: usize = 128;
const KEY_MAX: usize = 512;

fn health_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home
        .join("state")
        .join("notification-health.json")
}

/// `readHealth`: the stored record, or none when it is missing, unreadable or not an object.
fn read_health(ctx: &Ctx) -> Option<Map<String, Value>> {
    let bytes = std::fs::read(health_path(ctx)).ok()?;
    match quoted::parse_file(&bytes).ok()? {
        Value::Object(map) => Some(map),
        // `{...[]}` and `{...5}` spread nothing worth keeping; treat as a fresh record.
        _ => Some(Map::new()),
    }
}

fn write_health(ctx: &Ctx, record: Map<String, Value>) -> Result<(), CoreError> {
    write_private(
        &health_path(ctx),
        quoted::stringify(&Value::Object(record)).as_bytes(),
    )
    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))
}

fn locked<T>(ctx: &Ctx, f: impl FnOnce() -> Result<T, CoreError>) -> Result<T, CoreError> {
    with_lock(ctx, "notifications", LockOptions::default(), f)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
}

/// Connected clients, in storage order.
fn live(ctx: &Ctx) -> Vec<Map<String, Value>> {
    read_entries(ctx)
        .into_iter()
        .filter(|entry| ctx.now - number(entry, "heartbeatAt") <= LAPSE_S)
        .collect()
}

fn text<'a>(entry: &'a Map<String, Value>, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn now_value(ctx: &Ctx) -> Result<Value, CoreError> {
    js_number(ctx.now).ok_or_else(|| CoreError::new(Code::Internal, "clock is not finite"))
}

fn app_closed() -> CoreError {
    CoreError::new(Code::Unavailable, "The pacer app isn't open")
        .hint("Open the pacer app, then retry.")
}

/// `crypto.randomUUID()`.
fn uuid() -> Result<String, CoreError> {
    crate::client_control::new_id()
}

/// `notifications.test`: one `notify` event to the newest live desktop that presents banners.
pub fn notifications_test(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        params_object(&params)?;
        let clients = live(ctx);
        let Some(os) = clients.iter().rev().find(|c| {
            c.get("notifier") == Some(&Value::Bool(true)) && text(c, "kind") == "desktop"
        }) else {
            if clients.iter().any(|c| text(c, "kind") == "desktop") {
                return Err(
                    CoreError::new(Code::Unavailable, "macOS blocks pacer notifications").hint(
                        "Turn on Allow notifications for pacer in System Settings › Notifications.",
                    ),
                );
            }
            return Err(app_closed());
        };
        let client_id = text(os, "client_id").to_owned();
        let key = format!("test:{}", uuid()?);
        let sent_at = now_value(ctx)?;
        // The pending handle lands under the lock BEFORE the publish: an ack that races the
        // publish must find the new key, or it is treated as stale.
        locked(ctx, || {
            let mut next = read_health(ctx).unwrap_or_default();
            next.insert("key".into(), json!(key));
            next.insert("client_id".into(), json!(client_id));
            next.insert("sent_at".into(), sent_at.clone());
            next.remove("acked_at");
            next.remove("delivered");
            write_health(ctx, next)
        })?;
        let event = json!({"type": "entity", "data": {"kind": "notify", "id": key, "value": {
            "key": key, "title": "pacer test notification", "body": "If you see this, banners work.",
            "recipients": [client_id], "client_id": client_id}}});
        if !pacer_store::publish::publish(ctx, &[event])
            .transports
            .contains(&"outbox")
        {
            rollback(ctx, &key)?;
            return Err(CoreError::new(
                Code::Unavailable,
                "notification publish failed",
            ));
        }
        Ok(json!({"key": key, "client_id": client_id, "sent_at": sent_at}))
    })
}

fn rollback(ctx: &Ctx, key: &str) -> Result<(), CoreError> {
    locked(ctx, || {
        let mut current = read_health(ctx).unwrap_or_default();
        if current.get("key").and_then(Value::as_str) == Some(key) {
            for stale in ["key", "client_id", "sent_at"] {
                current.remove(stale);
            }
            write_health(ctx, current)?;
        }
        Ok(())
    })
}

/// A required string of 1 to `max` characters (`z.string().min(1).max(max)`; Zod counts
/// UTF-16 units, which equals code points below U+10000, so count code points as `id` does).
fn required_string(name: &str, value: Option<&Value>, max: usize, issues: &mut Vec<String>) {
    match value.and_then(Value::as_str) {
        None => issues.push(expected(name, "string", value)),
        Some("") => issues.push(too_small(name)),
        Some(s) if s.chars().count() > max => issues.push(too_big(name, max)),
        Some(_) => {}
    }
}

/// `C0` and `C1` controls (ESC included) out, then at most 512 UTF-16 units.
fn clean_error(message: &str) -> String {
    let units: Vec<u16> = message
        .encode_utf16()
        .filter(|u| !matches!(u, 0x00..=0x1f | 0x7f..=0x9f))
        .take(KEY_MAX)
        .collect();
    quoted::from_units(&units)
}

/// `notifications.ack`: the desktop's answer to a `notify` event.
pub fn notifications_ack(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params_object(&params)?;
        let mut issues = Vec::new();
        required_string("client_id", p.get("client_id"), ID_MAX, &mut issues);
        required_string("key", p.get("key"), KEY_MAX, &mut issues);
        if !p.get("delivered").is_some_and(Value::is_boolean) {
            issues.push(expected("delivered", "boolean", p.get("delivered")));
        }
        match p.get("error") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.chars().count() <= KEY_MAX => {}
            Some(Value::String(_)) => issues.push(too_big("error", KEY_MAX)),
            other => issues.push(expected("error", "string", other)),
        }
        finish(issues)?;
        // Stored strings are in the quoted form; compare in it.
        let quote = |name: &str| match quoted::from_utf8(p[name].clone()) {
            Value::String(s) => s,
            _ => String::new(),
        };
        let (client_id, key) = (quote("client_id"), quote("key"));
        let delivered = p["delivered"] == Value::Bool(true);
        let error = p.get("error").and_then(Value::as_str);
        if !live(ctx)
            .iter()
            .any(|c| text(c, "client_id") == client_id && text(c, "kind") == "desktop")
        {
            return Err(CoreError::new(
                Code::NotAllowed,
                "notifications.ack requires a live desktop client",
            ));
        }
        let now = now_value(ctx)?;
        locked(ctx, || {
            let current = read_health(ctx).unwrap_or_default();
            let pending = current.get("key").and_then(Value::as_str) == Some(key.as_str());
            // The pending test must have been targeted at the desktop acknowledging; a
            // different live desktop acking this key is a stale or forged response.
            if pending
                && current
                    .get("client_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty() && id != client_id)
            {
                return Err(CoreError::new(
                    Code::NotAllowed,
                    "notifications.ack client mismatch",
                ));
            }
            let mut next = current;
            if delivered {
                next.insert("last_ok_at".into(), now.clone());
            } else {
                let message = clean_error(error.unwrap_or("delivery failed"));
                next.insert("last_error".into(), json!({"at": now, "message": message}));
            }
            if pending {
                next.insert("acked_at".into(), now.clone());
                next.insert("delivered".into(), Value::Bool(delivered));
            }
            write_health(ctx, next)
        })?;
        Ok(json!({"ok": true}))
    })
}

/// `z.number().int().min(0).max(25).optional()` for `wait_s`.
fn wait_s(p: &Map<String, Value>) -> Result<Option<u64>, CoreError> {
    let Some(value) = p.get("wait_s") else {
        return Ok(None);
    };
    let issue = |text: String| CoreError::new(Code::InvalidInput, format!("wait_s: {text}"));
    let Some(n) = value.as_f64().filter(|_| value.is_number()) else {
        return Err(issue(format!(
            "Invalid input: expected number, received {}",
            crate::client_ops::type_name(Some(value))
        )));
    };
    if n.fract() != 0.0 || n.abs() > 9_007_199_254_740_991.0 {
        return Err(issue(match n.fract() == 0.0 {
            true if n < 0.0 => "Too small: expected int to be >=-9007199254740991".into(),
            true => "Too big: expected int to be <=9007199254740991".into(),
            false => "Invalid input: expected int, received number".into(),
        }));
    }
    if n < 0.0 {
        return Err(issue("Too small: expected number to be >=0".into()));
    }
    if n > REQUEST_MAX_WAIT_S as f64 {
        return Err(issue(format!(
            "Too big: expected number to be <={REQUEST_MAX_WAIT_S}"
        )));
    }
    Ok(Some(n as u64))
}

/// `notifications.request`: ask the newest live desktop to request macOS permission, then wait
/// for the answer it reports through its heartbeat.
pub fn notifications_request(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params_object(&params)?;
        let wait = wait_s(&p)?.unwrap_or(REQUEST_DEFAULT_WAIT_S);
        // The newest LIVE desktop, notifier or not, so the prompt reaches whatever runs.
        let clients = live(ctx);
        let Some(desktop) = clients.iter().rev().find(|c| text(c, "kind") == "desktop") else {
            return Err(app_closed());
        };
        let client_id = text(desktop, "client_id").to_owned();
        let event = json!({"type": "entity", "data": {"kind": "control",
            "id": format!("notifications.request:{}", uuid()?),
            "value": {"action": "notifications.request", "recipients": [client_id], "client_id": client_id}}});
        let _ = pacer_store::publish::publish(ctx, &[event]);
        let deadline = Instant::now() + Duration::from_secs(wait.min(REQUEST_MAX_WAIT_S));
        let mut permission = desktop.get("notification_permission").cloned();
        while Instant::now() <= deadline {
            if let Some(entry) = live(ctx).iter().find(|c| text(c, "client_id") == client_id) {
                permission = entry.get("notification_permission").cloned();
            }
            if permission
                .as_ref()
                .is_some_and(|v| v.as_str().is_some_and(|s| s != "not_determined"))
            {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
        let last = live(ctx)
            .into_iter()
            .find(|c| text(c, "client_id") == client_id)
            .and_then(|c| c.get("notification_permission").cloned());
        let mut reply = Map::new();
        reply.insert("client_id".into(), json!(client_id));
        if let Some(permission) = last {
            reply.insert("permission".into(), permission);
        }
        Ok(Value::Object(reply))
    })
}

#[cfg(test)]
mod tests;
