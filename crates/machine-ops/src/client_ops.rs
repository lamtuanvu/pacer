//! Native `client.register`, `client.heartbeat`, `client.list` and `client.control.*`
//! (`src/clients/registry.ts`, `src/api/ops-client-control.ts`).
//!
//! Rust owns the published params, the client registry file `state/clients.json` and the
//! in-memory control broker (`client_control`). Nothing is forwarded to the TypeScript core.
//! `client.register capture:true` also enrols a desktop capture worker (`capture_ops`).
#![allow(clippy::result_large_err)]
use crate::client_control::{knows_request, knows_worker, normalize_action, with_broker};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    fsutil::write_private,
};
use pacer_js_json::quoted;
use serde_json::{Map, Number, Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

pub const CLIENT_OPS: &[&str] = &[
    "client.register",
    "client.heartbeat",
    "client.list",
    "client.control.enroll",
    "client.control.targets",
    "client.control.request",
    "client.control.result",
    "client.control.claim",
    "client.control.complete",
];

const KINDS: &[&str] = &["app", "desktop", "orca", "tui", "status", "tray", "cli"];
const PERMISSIONS: &[&str] = &[
    "not_determined",
    "denied",
    "authorized",
    "provisional",
    "ephemeral",
    "unsupported",
];
const ALERTS: &[&str] = &["none", "banner", "alert"];
const LEASE_S: u64 = 30;
pub(crate) const LAPSE_S: f64 = 45.0;
const KEEP_S: f64 = 86400.0;
const ID_MAX: usize = 128;
const ROUTE_MAX: usize = 2048;
const UUID_PATTERN: &str = "/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/";
const TOKEN_PATTERN: &str = "/^[0-9a-f]{64}$/";
const ROUTE_PATTERN: &str = r"/^\/(?!\/)[^\u0000-\u001f]*$/";
const DISCRIMINATOR: &str = "action.type: Invalid discriminator value. Expected 'theme.get' | 'theme.set' | 'navigate' | 'window' | 'tray' | 'launch-at-login' | 'quit'";

/// Serializes this process's read-modify-write of the registry file. TypeScript relied on
/// its single thread for the same guarantee.
static REGISTRY: Mutex<()> = Mutex::new(());

/// Whether a live client of `kind` is registered as `client_id`.
pub(crate) fn client_connected(ctx: &Ctx, client_id: &str, kind: &str) -> bool {
    read_entries(ctx).into_iter().any(|entry| {
        ctx.now - number(&entry, "heartbeatAt") <= LAPSE_S
            && entry.get("client_id").and_then(Value::as_str) == Some(client_id)
            && entry.get("kind").and_then(Value::as_str) == Some(kind)
    })
}

pub fn is_client_op(op: &str) -> bool {
    CLIENT_OPS.contains(&op)
}

/// Callers holding a work grant, enforcement token or assistant grant may not use `client.*`.
pub(crate) fn scoped_caller(ctx: &Ctx) -> bool {
    [
        "PACER_WORK_GRANT",
        "PACER_ENFORCEMENT_TOKEN",
        "PACER_ASSISTANT_GRANT",
        "PACER_RUN_GRANT",
    ]
    .iter()
    .any(|name| ctx.env.get(*name).is_some_and(|value| !value.is_empty()))
}

/// Canvas report workers, and the claims and completions of workers the Rust broker does not
/// hold, stay with the TypeScript core's canvas report broker until the canvas area takes
/// report requests (S6.C6). Never forwarded with the core off or for a scoped caller.
pub fn client_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() || scoped_caller(ctx) {
        return false;
    }
    let home = ctx.pacer_home.as_path();
    let text = |key: &str| params.get(key).and_then(Value::as_str);
    match op {
        "client.control.enroll" => params
            .get("features")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|f| f.as_str().is_some_and(|f| f.starts_with("canvas.report:")))
            }),
        "client.control.claim" => {
            text("client_id").is_some_and(|id| !knows_worker(home, ctx.now, id))
        }
        "client.control.complete" => {
            text("request_id").is_some_and(|id| !knows_request(home, ctx.now, id))
        }
        _ => false,
    }
}

pub fn client_register(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { call(ctx, "client.register", params) })
}

pub fn client_heartbeat(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { call(ctx, "client.heartbeat", params) })
}

pub fn client_list(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { call(ctx, "client.list", params) })
}

macro_rules! control_op {
    ($name:ident, $op:literal) => {
        pub fn $name(ctx: &Ctx, params: Value) -> OpFuture<'_> {
            Box::pin(async move { call(ctx, $op, params) })
        }
    };
}
control_op!(control_enroll, "client.control.enroll");
control_op!(control_targets, "client.control.targets");
control_op!(control_request, "client.control.request");
control_op!(control_result, "client.control.result");
control_op!(control_claim, "client.control.claim");
control_op!(control_complete, "client.control.complete");

pub fn call(ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
    if scoped_caller(ctx) {
        return Err(CoreError::new(
            Code::NotAllowed,
            format!("{op} is not available to this caller"),
        ));
    }
    let p = params_object(&params)?;
    finish(issues(op, &p)?)?;
    let home = ctx.pacer_home.as_path();
    let text = |key: &str| p.get(key).and_then(Value::as_str).unwrap_or_default();
    match op {
        "client.register" => {
            let mut registration = register(ctx, &p)?;
            if p.get("capture") == Some(&Value::Bool(true)) {
                let id = registration["client_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                registration["capture_worker"] =
                    Value::String(crate::capture_ops::enrol(ctx, &id)?);
            }
            Ok(registration)
        }
        "client.heartbeat" => heartbeat(ctx, &p),
        "client.list" => Ok(Value::Array(
            read_entries(ctx)
                .into_iter()
                .filter(|entry| ctx.now - number(entry, "heartbeatAt") <= LAPSE_S)
                .map(Value::Object)
                .collect(),
        )),
        "client.control.enroll" => {
            let features: Vec<String> = p
                .get("features")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            with_broker(home, ctx.now, |b| {
                b.enroll(text("kind"), text("window"), &features)
            })
        }
        "client.control.targets" => with_broker(home, ctx.now, |b| Ok(b.targets())),
        "client.control.request" => {
            let action = p
                .get("action")
                .and_then(Value::as_object)
                .map(normalize_action)
                .unwrap_or(Value::Null);
            with_broker(home, ctx.now, |b| b.request(text("client_id"), action))
        }
        "client.control.result" => with_broker(home, ctx.now, |b| b.result(text("request_id"))),
        "client.control.claim" => with_broker(home, ctx.now, |b| {
            b.claim(text("client_id"), text("worker_token"))
        }),
        "client.control.complete" => with_broker(home, ctx.now, |b| {
            b.complete(
                text("request_id"),
                text("worker_token"),
                p.get("result").cloned(),
                p.get("error").and_then(Value::as_str),
            )
        }),
        _ => Err(CoreError::new(
            Code::UnknownOp,
            format!("unknown operation \"{op}\""),
        )),
    }
}

// Published params, in Zod's issue order.

pub(crate) fn type_name(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

pub(crate) fn params_object(params: &Value) -> Result<Map<String, Value>, CoreError> {
    match params {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        other => Err(CoreError::new(
            Code::InvalidInput,
            format!(
                "params: Invalid input: expected object, received {}",
                type_name(Some(other))
            ),
        )),
    }
}

pub(crate) fn finish(issues: Vec<String>) -> Result<(), CoreError> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(CoreError::new(Code::InvalidInput, issues.join("; ")))
    }
}

pub(crate) fn expected(name: &str, kind: &str, value: Option<&Value>) -> String {
    format!(
        "{name}: Invalid input: expected {kind}, received {}",
        type_name(value)
    )
}

/// `z.enum(allowed)`; returns whether the value passed.
fn enum_field(
    name: &str,
    value: Option<&Value>,
    allowed: &[&str],
    issues: &mut Vec<String>,
) -> bool {
    if value
        .and_then(Value::as_str)
        .is_some_and(|text| allowed.contains(&text))
    {
        return true;
    }
    let options: Vec<String> = allowed.iter().map(|item| format!("\"{item}\"")).collect();
    issues.push(format!(
        "{name}: Invalid option: expected one of {}",
        options.join("|")
    ));
    false
}

fn optional_enum(
    name: &str,
    value: Option<&Value>,
    allowed: &[&str],
    issues: &mut Vec<String>,
) -> bool {
    value.is_none() || enum_field(name, value, allowed, issues)
}

fn optional_bool(name: &str, value: Option<&Value>, issues: &mut Vec<String>) -> bool {
    if value.is_none_or(Value::is_boolean) {
        return true;
    }
    issues.push(expected(name, "boolean", value));
    false
}

/// `id`: `z.string().min(1).max(128)`; Zod counts code points.
fn id_field(name: &str, value: Option<&Value>, issues: &mut Vec<String>) {
    match value.and_then(Value::as_str) {
        None => issues.push(expected(name, "string", value)),
        Some("") => issues.push(too_small(name)),
        Some(text) if text.chars().count() > ID_MAX => issues.push(too_big(name, ID_MAX)),
        Some(_) => {}
    }
}

pub(crate) fn too_small(name: &str) -> String {
    format!("{name}: Too small: expected string to have >=1 characters")
}

pub(crate) fn too_big(name: &str, max: usize) -> String {
    format!("{name}: Too big: expected string to have <={max} characters")
}

fn lower_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_uuid(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(part, len)| part.len() == len && lower_hex(part))
}

fn is_token(text: &str) -> bool {
    text.len() == 64 && lower_hex(text)
}

fn pattern_field(
    name: &str,
    value: Option<&Value>,
    matches: fn(&str) -> bool,
    pattern: &str,
    issues: &mut Vec<String>,
) {
    match value.and_then(Value::as_str) {
        None => issues.push(expected(name, "string", value)),
        Some(text) if matches(text) => {}
        Some(_) => issues.push(format!(
            "{name}: Invalid string: must match pattern {pattern}"
        )),
    }
}

fn uuid_field(name: &str, value: Option<&Value>, issues: &mut Vec<String>) {
    pattern_field(name, value, is_uuid, UUID_PATTERN, issues);
}

fn token_field(name: &str, value: Option<&Value>, issues: &mut Vec<String>) {
    pattern_field(name, value, is_token, TOKEN_PATTERN, issues);
}

fn route_matches(route: &str) -> bool {
    let mut chars = route.chars();
    chars.next() == Some('/')
        && !route[1..].starts_with('/')
        && chars.all(|c| !('\u{0}'..='\u{1f}').contains(&c))
}

/// `z.string().min(1).max(2048).regex(...)`: length issues do not stop the pattern check.
fn route_field(value: Option<&Value>, issues: &mut Vec<String>) {
    const NAME: &str = "action.route";
    let Some(route) = value.and_then(Value::as_str) else {
        issues.push(expected(NAME, "string", value));
        return;
    };
    if route.is_empty() {
        issues.push(too_small(NAME));
    }
    if route.chars().count() > ROUTE_MAX {
        issues.push(too_big(NAME, ROUTE_MAX));
    }
    if !route_matches(route) {
        issues.push(format!(
            "{NAME}: Invalid string: must match pattern {ROUTE_PATTERN}"
        ));
    }
}

/// `clientAction`, the discriminated union in `src/clients/control.ts`.
fn action_field(value: Option<&Value>, issues: &mut Vec<String>) {
    let Some(action) = value.and_then(Value::as_object) else {
        issues.push(expected("action", "object", value));
        return;
    };
    match action.get("type").and_then(Value::as_str) {
        Some("theme.get" | "quit") => {}
        Some("theme.set") => {
            enum_field(
                "action.value",
                action.get("value"),
                &["system", "light", "dark"],
                issues,
            );
        }
        Some("navigate") => route_field(action.get("route"), issues),
        Some("window") => {
            enum_field(
                "action.action",
                action.get("action"),
                &["show", "minimize", "toggle-maximize", "close"],
                issues,
            );
        }
        Some("tray") => {
            enum_field(
                "action.action",
                action.get("action"),
                &["show", "hide"],
                issues,
            );
        }
        Some("launch-at-login") => {
            if !action.get("enabled").is_some_and(Value::is_boolean) {
                issues.push(expected("action.enabled", "boolean", action.get("enabled")));
            }
        }
        _ => issues.push(DISCRIMINATOR.to_owned()),
    }
}

/// `z.array(z.string().max(64)).max(16).optional()`.
fn features_field(value: Option<&Value>, issues: &mut Vec<String>) {
    let Some(value) = value else { return };
    let Some(items) = value.as_array() else {
        issues.push(expected("features", "array", Some(value)));
        return;
    };
    if items.len() > 16 {
        issues.push("features: Too big: expected array to have <=16 items".to_owned());
    }
    for (index, item) in items.iter().enumerate() {
        let name = format!("features.{index}");
        match item.as_str() {
            None => issues.push(expected(&name, "string", Some(item))),
            Some(text) if text.chars().count() > 64 => issues.push(too_big(&name, 64)),
            Some(_) => {}
        }
    }
}

fn register_issues(p: &Map<String, Value>) -> Vec<String> {
    let mut issues = Vec::new();
    // Zod runs the object's refinement unless an issue aborted it; only `min` does not abort.
    let mut clean = enum_field("kind", p.get("kind"), KINDS, &mut issues);
    match p.get("version").and_then(Value::as_str) {
        None => {
            issues.push(expected("version", "string", p.get("version")));
            clean = false;
        }
        Some("") => issues.push(too_small("version")),
        Some(_) => {}
    }
    clean &= optional_bool("notifier", p.get("notifier"), &mut issues);
    clean &= optional_bool("capture", p.get("capture"), &mut issues);
    clean &= optional_enum(
        "notification_permission",
        p.get("notification_permission"),
        PERMISSIONS,
        &mut issues,
    );
    clean &= optional_enum(
        "notification_alerts",
        p.get("notification_alerts"),
        ALERTS,
        &mut issues,
    );
    if clean
        && p.get("capture") == Some(&Value::Bool(true))
        && p.get("kind").and_then(Value::as_str) != Some("desktop")
    {
        issues.push("capture: Only desktop clients can enroll a capture worker".to_owned());
    }
    issues
}

fn issues(op: &str, p: &Map<String, Value>) -> Result<Vec<String>, CoreError> {
    let mut out = Vec::new();
    match op {
        "client.register" => return Ok(register_issues(p)),
        "client.heartbeat" => {
            id_field("client_id", p.get("client_id"), &mut out);
            optional_bool("notifier", p.get("notifier"), &mut out);
            optional_enum(
                "notification_permission",
                p.get("notification_permission"),
                PERMISSIONS,
                &mut out,
            );
            optional_enum(
                "notification_alerts",
                p.get("notification_alerts"),
                ALERTS,
                &mut out,
            );
        }
        "client.list" | "client.control.targets" => {}
        "client.control.enroll" => {
            enum_field("kind", p.get("kind"), &["app", "desktop"], &mut out);
            enum_field("window", p.get("window"), &["main", "tray"], &mut out);
            features_field(p.get("features"), &mut out);
        }
        "client.control.request" => {
            uuid_field("client_id", p.get("client_id"), &mut out);
            action_field(p.get("action"), &mut out);
        }
        "client.control.result" => uuid_field("request_id", p.get("request_id"), &mut out),
        "client.control.claim" => {
            uuid_field("client_id", p.get("client_id"), &mut out);
            token_field("worker_token", p.get("worker_token"), &mut out);
        }
        "client.control.complete" => {
            uuid_field("request_id", p.get("request_id"), &mut out);
            token_field("worker_token", p.get("worker_token"), &mut out);
            optional_enum(
                "error",
                p.get("error"),
                &["unsupported", "client_failed", "navigation_cancelled"],
                &mut out,
            );
        }
        _ => {
            return Err(CoreError::new(
                Code::UnknownOp,
                format!("unknown operation \"{op}\""),
            ));
        }
    }
    Ok(out)
}

// The registry file.

fn registry_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("state").join("clients.json")
}

/// The number serde prints as `JSON.stringify` does: whole safe values are integers.
pub(crate) fn js_number(n: f64) -> Option<Value> {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        return Some(Value::from(n as i64));
    }
    Number::from_f64(n).map(Value::Number)
}

pub(crate) fn number(entry: &Map<String, Value>, key: &str) -> f64 {
    entry.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN)
}

fn is_entry_text(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

fn is_enum(value: Option<&Value>, allowed: &[&str]) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| allowed.contains(&text))
}

/// `entrySchema`: known keys in schema order, or `None` for an invalid entry.
fn parse_entry(value: &Value) -> Option<Map<String, Value>> {
    let entry = value.as_object()?;
    let finite = |key: &str| {
        entry
            .get(key)
            .filter(|value| value.is_number())
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
    };
    if !is_entry_text(entry.get("client_id"))
        || !is_enum(entry.get("kind"), KINDS)
        || !is_entry_text(entry.get("version"))
        || !entry.get("notifier").is_some_and(Value::is_boolean)
    {
        return None;
    }
    let (registered, heartbeat) = (finite("registeredAt")?, finite("heartbeatAt")?);
    let mut out = Map::new();
    for key in ["client_id", "kind", "version", "notifier"] {
        out.insert(key.into(), entry[key].clone());
    }
    out.insert("registeredAt".into(), js_number(registered)?);
    out.insert("heartbeatAt".into(), js_number(heartbeat)?);
    for (key, allowed) in [
        ("notification_permission", PERMISSIONS),
        ("notification_alerts", ALERTS),
    ] {
        if let Some(value) = entry.get(key) {
            if !is_enum(Some(value), allowed) {
                return None;
            }
            out.insert(key.into(), value.clone());
        }
    }
    if entry.contains_key("permission_changed_at") {
        out.insert(
            "permission_changed_at".into(),
            js_number(finite("permission_changed_at")?)?,
        );
    }
    Some(out)
}

/// `read`: one invalid entry empties the whole list, as `z.array().safeParse` does.
pub(crate) fn read_entries(ctx: &Ctx) -> Vec<Map<String, Value>> {
    fs::read(registry_path(ctx))
        .ok()
        .and_then(|bytes| quoted::parse_file(&bytes).ok())
        .and_then(|value| value.as_array()?.iter().map(parse_entry).collect())
        .unwrap_or_default()
}

fn write_entries(ctx: &Ctx, entries: Vec<Map<String, Value>>) -> Result<(), CoreError> {
    let list = Value::Array(entries.into_iter().map(Value::Object).collect());
    write_private(&registry_path(ctx), quoted::stringify(&list).as_bytes())
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))
}

fn now_value(ctx: &Ctx) -> Result<Value, CoreError> {
    js_number(ctx.now).ok_or_else(|| CoreError::new(Code::Internal, "clock is not finite"))
}

fn register(ctx: &Ctx, p: &Map<String, Value>) -> Result<Value, CoreError> {
    let _guard = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let mut entries = read_entries(ctx);
    entries.retain(|entry| ctx.now - number(entry, "heartbeatAt") <= KEEP_S);
    let client_id = crate::client_control::new_id()?;
    let now = now_value(ctx)?;
    // `{...options, notifier, client_id, ...}`: an omitted notifier lands after the options.
    let mut entry = Map::new();
    for key in [
        "kind",
        "version",
        "notifier",
        "notification_permission",
        "notification_alerts",
    ] {
        if let Some(value) = p.get(key) {
            entry.insert(key.into(), quoted::from_utf8(value.clone()));
        }
    }
    if !entry.contains_key("notifier") {
        entry.insert("notifier".into(), Value::Bool(false));
    }
    entry.insert("client_id".into(), Value::String(client_id.clone()));
    entry.insert("registeredAt".into(), now.clone());
    entry.insert("heartbeatAt".into(), now);
    entries.push(entry);
    write_entries(ctx, entries)?;
    Ok(json!({"client_id": client_id, "lease_s": LEASE_S}))
}

/// A real permission state: present and not the unbundled build's `unsupported` placeholder.
fn real_permission(value: Option<&Value>) -> bool {
    value.is_some_and(|value| value != "unsupported")
}

fn heartbeat(ctx: &Ctx, p: &Map<String, Value>) -> Result<Value, CoreError> {
    let id = p["client_id"].as_str().unwrap_or_default();
    let _guard = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let mut entries = read_entries(ctx);
    let Some(entry) = entries
        .iter_mut()
        .find(|entry| entry["client_id"].as_str() == Some(id))
    else {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("unknown client \"{id}\""),
        ));
    };
    entry.insert("heartbeatAt".into(), now_value(ctx)?);
    if let Some(notifier) = p.get("notifier") {
        entry.insert("notifier".into(), notifier.clone());
    }
    let (permission, alerts) = (
        p.get("notification_permission"),
        p.get("notification_alerts"),
    );
    let stored_permission = entry.get("notification_permission");
    let stored_alerts = entry.get("notification_alerts");
    let changed = (real_permission(permission)
        && real_permission(stored_permission)
        && stored_permission != permission)
        || (alerts.is_some() && stored_alerts.is_some() && stored_alerts != alerts);
    if let Some(value) = permission {
        entry.insert("notification_permission".into(), value.clone());
    }
    if let Some(value) = alerts {
        entry.insert("notification_alerts".into(), value.clone());
    }
    if changed {
        entry.insert("permission_changed_at".into(), now_value(ctx)?);
    }
    write_entries(ctx, entries)?;
    Ok(json!({"ok": true}))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ctx(now: f64) -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let ctx = Ctx::with(home.clone(), home.join(".pacer"), Default::default(), now);
        (dir, ctx)
    }

    fn run(ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async { call(ctx, op, params) })
    }

    #[test]
    fn a_new_entry_keeps_the_typescript_key_order() {
        let (_dir, ctx) = ctx(1000.5);
        let params = json!({"version": "1", "kind": "tui", "notification_alerts": "none"});
        let id = run(&ctx, "client.register", params).unwrap()["client_id"].clone();
        let text = fs::read_to_string(registry_path(&ctx)).unwrap();
        assert_eq!(
            text,
            format!(
                r#"[{{"kind":"tui","version":"1","notification_alerts":"none","notifier":false,"client_id":{id},"registeredAt":1000.5,"heartbeatAt":1000.5}}]"#
            )
        );
    }

    #[test]
    fn one_invalid_entry_empties_the_list() {
        let (_dir, ctx) = ctx(10.0);
        fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
        fs::write(registry_path(&ctx), r#"[{"client_id":""}]"#).unwrap();
        assert_eq!(run(&ctx, "client.list", json!({})).unwrap(), json!([]));
    }

    #[test]
    fn only_a_change_between_two_real_states_stamps_the_marker() {
        let (_dir, ctx) = ctx(10.0);
        let id = run(
            &ctx,
            "client.register",
            json!({"kind": "desktop", "version": "1", "notification_permission": "unsupported"}),
        )
        .unwrap()["client_id"]
            .clone();
        let beat = |permission: &str| {
            run(
                &ctx,
                "client.heartbeat",
                json!({"client_id": id, "notification_permission": permission}),
            )
            .unwrap();
            run(&ctx, "client.list", json!({})).unwrap()[0].clone()
        };
        assert!(beat("authorized").get("permission_changed_at").is_none());
        assert_eq!(beat("denied")["permission_changed_at"], json!(10));
    }

    #[test]
    fn routes_follow_the_published_pattern() {
        assert!(route_matches("/settings"));
        assert!(route_matches("/"));
        for route in ["", "settings", "//host", "/a\nb", "/a\u{1f}"] {
            assert!(!route_matches(route), "{route:?}");
        }
    }

    #[test]
    fn scoped_callers_are_refused() {
        let (_dir, mut ctx) = ctx(10.0);
        ctx.env.insert("PACER_WORK_GRANT".into(), "pwg_x".into());
        let error = run(&ctx, "client.control.targets", json!({})).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
    }
}
