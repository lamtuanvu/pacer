//! The static responder (runs inside the wrapper) and the JSON-RPC messages
//! pacer builds for the agent.
//!
//! Autonomous profile, no wider than today (R3-B1). Today's launches pass the
//! harness's own approve-everything flag (`opencode --auto`, `grok
//! --always-approve`, `src/exec/launch.ts`), which has no list of tool kinds in
//! TypeScript. The kinds below are the design's protocol form of that flag
//! (§3.6): every ACP tool kind except `switch_mode`. A missing or unknown kind
//! is rejected. `allow_always` is never chosen.
//!
//! Every reply is built from scratch from the request id and one option id
//! read from the request: nothing the agent sent is forwarded.

use pacer_exec::driver::PermissionProfile;
use serde_json::{Value, json};

pub const PERMISSION_METHOD: &str = "session/request_permission";

/// Tool kinds the autonomous profile approves (`allow_once`).
pub const ALLOWED_KINDS: [&str; 9] = [
    "read", "edit", "delete", "move", "search", "execute", "think", "fetch", "other",
];

/// The longest tool title kept in an event summary.
pub const TITLE_MAX: usize = 128;

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// A JSON-RPC id pacer will answer: a string or an integer.
fn usable_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

pub fn result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The `session/request_permission` outcome that cancels the request.
pub fn cancelled(id: &Value) -> Value {
    result(id, json!({"outcome": {"outcome": "cancelled"}}))
}

fn selected(id: &Value, option_id: &str) -> Value {
    result(
        id,
        json!({"outcome": {"outcome": "selected", "optionId": option_id}}),
    )
}

/// The `optionId` of the first option whose `kind` is exactly `kind`.
fn option_of_kind<'a>(options: &'a Value, kind: &str) -> Option<&'a str> {
    options.as_array()?.iter().find_map(|o| {
        (str_of(o, "kind") == Some(kind))
            .then(|| str_of(o, "optionId"))
            .flatten()
            .filter(|id| !id.is_empty())
    })
}

/// The answer to a `session/request_permission` under the autonomous
/// profile: `allow_once` for [`ALLOWED_KINDS`], `reject_once` otherwise
/// (`switch_mode`, an unknown or missing kind, or no `allow_once` option),
/// and `cancelled` when the agent offers no suitable option.
pub fn permission_reply(id: &Value, params: &Value) -> Value {
    let kind = params
        .get("toolCall")
        .and_then(|t| str_of(t, "kind"))
        .unwrap_or("");
    let options = params.get("options").unwrap_or(&Value::Null);
    if ALLOWED_KINDS.contains(&kind)
        && let Some(option) = option_of_kind(options, "allow_once")
    {
        return selected(id, option);
    }
    match option_of_kind(options, "reject_once") {
        Some(option) => selected(id, option),
        None => cancelled(id),
    }
}

/// An answer to an agent request that needs no service. `cancelling` is set
/// once pacer sent `session/cancel`: from then on every permission request is
/// answered `cancelled`, as the protocol requires. Anything that is not a
/// request with a usable id gets no answer.
pub fn respond(msg: &Value, profile: &PermissionProfile, cancelling: bool) -> Option<Value> {
    let method = str_of(msg, "method")?;
    let id = msg.get("id")?;
    if !usable_id(id) {
        // A request with an id pacer cannot echo as a string or integer
        // (null, a float, an object): refused, never left hanging.
        return Some(error(
            id,
            -32600,
            "pacer answers string or integer ids only",
        ));
    }
    if method != PERMISSION_METHOD {
        // Drift (E14): fs and terminal are not offered; anything else is
        // unknown. A method-not-found error, never left hanging.
        let name: String = method.chars().take(TITLE_MAX).collect();
        return Some(error(
            id,
            -32601,
            &format!("pacer does not support the request {name}"),
        ));
    }
    if cancelling {
        return Some(cancelled(id));
    }
    match profile {
        PermissionProfile::Autonomous => Some(permission_reply(
            id,
            msg.get("params").unwrap_or(&Value::Null),
        )),
        // Ask runs through no wrapper; a permission request is never granted
        // here, only cancelled.
        PermissionProfile::Ask(_) => Some(cancelled(id)),
    }
}

/// The summary kept for a permission request: kind and a capped title.
pub fn permission_summary(params: &Value) -> String {
    let call = params.get("toolCall").unwrap_or(&Value::Null);
    let kind = str_of(call, "kind").unwrap_or("unknown");
    let title = clean(
        str_of(call, "title")
            .or_else(|| str_of(call, "toolCallId"))
            .unwrap_or(""),
    );
    format!("{}: {title}", clean(kind))
}

/// Agent-supplied text for an event summary: control characters dropped,
/// length capped.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(TITLE_MAX)
        .collect()
}
