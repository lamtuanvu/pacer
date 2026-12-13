//! The static responder (runs inside the wrapper), the thread-settings gate
//! and the answers the service sends for questions.
//!
//! Autonomous profile, no wider than today (R3-B1). Today's launch is
//! `codex exec --dangerously-bypass-approvals-and-sandbox`, with no approval
//! host. The driver asks for `approvalPolicy: "never"` and
//! `sandbox: "danger-full-access"`, so no approval request should arrive. Any
//! that does is declined here (an anomaly the fold journals with a warning).
//! Nothing is ever accepted, and never `acceptForSession` or an execpolicy
//! amendment. The two user-input methods are questions for the human. Every
//! other server request fails closed with a JSON-RPC error.

use super::decode::{Fold, id_value};
use pacer_exec::driver::{AdapterError, DriverState};
use serde_json::{Map, Value, json};

pub const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
pub const FILE_APPROVAL: &str = "item/fileChange/requestApproval";
pub const PERMISSIONS_APPROVAL: &str = "item/permissions/requestApproval";
pub const MCP_ELICITATION: &str = "mcpServer/elicitation/request";
/// The v1 approval methods, still served by older app-servers.
pub const LEGACY_EXEC_APPROVAL: &str = "execCommandApproval";
pub const LEGACY_PATCH_APPROVAL: &str = "applyPatchApproval";
/// Both user-input methods are decoded as a question (design §3.6); which one
/// the installed Codex emits is UNVERIFIED (S1.20 report).
pub const USER_INPUT_METHODS: [&str; 2] = ["item/tool/requestUserInput", "tool/requestUserInput"];

/// The JSON-RPC error code for a server request pacer does not serve.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// The JSON-RPC error code pacer uses for a declined question.
pub const DECLINED: i64 = -32000;

/// The approval policy and sandbox the autonomous profile asks for.
pub const APPROVAL_POLICY: &str = "never";
pub const SANDBOX: &str = "danger-full-access";

/// What a server request is, by method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRequest {
    Approval,
    Question,
    Unknown,
}

pub fn classify(method: &str) -> ServerRequest {
    match method {
        COMMAND_APPROVAL
        | FILE_APPROVAL
        | PERMISSIONS_APPROVAL
        | MCP_ELICITATION
        | LEGACY_EXEC_APPROVAL
        | LEGACY_PATCH_APPROVAL => ServerRequest::Approval,
        m if USER_INPUT_METHODS.contains(&m) => ServerRequest::Question,
        _ => ServerRequest::Unknown,
    }
}

/// A JSON-RPC result, built from scratch (no `jsonrpc` field: the app-server
/// wire omits it).
pub fn result(id: &Value, body: Value) -> Value {
    json!({"id": id, "result": body})
}

pub fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"id": id, "error": {"code": code, "message": message}})
}

/// The decline for one approval method. Only the decline values of each
/// method's decision type: `decline` (v2), `denied` (v1), `action: decline`
/// (elicitation). The `item/permissions/requestApproval` shape follows the
/// TypeScript driver and is UNVERIFIED.
fn decline(method: &str) -> Value {
    match method {
        LEGACY_EXEC_APPROVAL | LEGACY_PATCH_APPROVAL => json!({"decision": "denied"}),
        MCP_ELICITATION => json!({"action": "decline", "content": null}),
        _ => json!({"decision": "decline"}),
    }
}

/// The wrapper's answer to a server request that needs no service: a decline
/// for every approval, an error for an unknown request, and `None` for a
/// question (left open for the human) and anything that is not a request.
pub fn respond(msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str)?;
    let id = msg
        .get("id")
        .filter(|id| id.is_string() || id.is_number())?;
    match classify(method) {
        ServerRequest::Approval => Some(result(id, decline(method))),
        ServerRequest::Question => None,
        ServerRequest::Unknown => Some(error(
            id,
            METHOD_NOT_FOUND,
            &format!("pacer does not serve the request {method}"),
        )),
    }
}

fn setting<'a>(opened: &'a Value, key: &str) -> Option<&'a Value> {
    opened
        .get(key)
        .or_else(|| opened.get("thread").and_then(|t| t.get(key)))
}

/// The `thread/start` or `thread/resume` response must report exactly the
/// autonomous settings: `approvalPolicy: "never"` and full access. The live
/// server may override launch settings (`codex-turn.ts:208-221`), so a
/// response that reports anything else, or nothing, refuses the attempt. Full
/// access may read `danger-full-access` or `sandboxPolicy` `dangerFullAccess`
/// (which one the installed Codex reports is UNVERIFIED).
pub fn assert_autonomous(opened: &Value) -> Result<(), AdapterError> {
    if !opened.is_object() {
        return Err(AdapterError::Protocol(
            "codex returned no thread settings".into(),
        ));
    }
    let policy = setting(opened, "approvalPolicy");
    if policy.and_then(Value::as_str) != Some(APPROVAL_POLICY) {
        return Err(AdapterError::Protocol(format!(
            "codex reported approvalPolicy {}; the autonomous profile needs {APPROVAL_POLICY}",
            shown(policy)
        )));
    }
    let sandbox = setting(opened, "sandbox").or_else(|| setting(opened, "sandboxPolicy"));
    let full = |s: &str| s == SANDBOX || s == "dangerFullAccess";
    let ok = match sandbox {
        Some(Value::String(s)) => full(s),
        Some(Value::Object(o)) => o.get("type").and_then(Value::as_str).is_some_and(full),
        _ => false,
    };
    if !ok {
        return Err(AdapterError::Protocol(format!(
            "codex reported sandbox {}; the autonomous profile needs {SANDBOX}",
            shown(sandbox)
        )));
    }
    Ok(())
}

/// A value for an error text: short, on one line.
fn shown(v: Option<&Value>) -> String {
    let text = v.map_or_else(|| "(none)".to_string(), Value::to_string);
    text.chars()
        .take(200)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The longest human reply pacer forwards.
const REPLY_MAX: usize = 64 * 1024;

fn capped(text: &str) -> String {
    match text.char_indices().nth(REPLY_MAX) {
        Some((cut, _)) => text[..cut].to_string(),
        None => text.to_string(),
    }
}

fn reply_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => {
            let parts: Vec<String> = o
                .get("answers")
                .and_then(Value::as_object)?
                .iter()
                .filter_map(|(q, a)| a.as_str().map(|a| format!("{q}: {a}")))
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

/// The trait-level answer, which cannot see the fold: a JSON-RPC error that
/// carries the human's reply as its message. Nothing from `value` but the
/// reply text reaches the wire, so it can never accept an approval. Questions
/// are answered with [`answer_open`].
pub fn answer_message(id: &Value, value: &Value) -> Value {
    let message = match reply_text(value) {
        Some(reply) => format!("The user answered: {}", capped(&reply)),
        None => "pacer could not answer this request".into(),
    };
    error(id, DECLINED, &message)
}

/// The answer to an open user-input question in the fold `st`, rebuilt from
/// scratch:
/// - a string answers every question with that text;
/// - `{"answers": {key: text}}` keeps only string answers whose key is a
///   question id or question text the agent asked;
/// - `{"deny": text}` declines with a JSON-RPC error carrying the text.
///
/// The result is `{answers: {<question id>: {answers: [text]}}}` (the
/// app-server's `ToolRequestUserInputResponse`, UNVERIFIED) with the ids
/// taken from the fold, and the request id rebuilt from the fold too. Any id
/// that is not an open question is refused.
pub fn answer_open(
    st: &DriverState,
    request: &Value,
    value: &Value,
) -> Result<Value, AdapterError> {
    let fold: Fold = serde_json::from_value(st.0.clone()).unwrap_or_default();
    let key = super::decode::id_key(request);
    let asked = match (fold.open.get(&key), fold.questions.get(&key)) {
        (Some(kind), Some(q)) if kind == "question" => q.clone(),
        _ => {
            return Err(AdapterError::Protocol(format!(
                "{key} is not an open codex question"
            )));
        }
    };
    let id = id_value(&key);
    let pairs: Vec<(String, String)> = asked
        .iter()
        .filter_map(|q| {
            Some((
                q.get("id")?.as_str()?.to_string(),
                q.get("question")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ))
        })
        .collect();
    let mut answers = Map::new();
    match value {
        Value::String(reply) => {
            for (qid, _) in &pairs {
                answers.insert(qid.clone(), json!({"answers": [capped(reply)]}));
            }
        }
        Value::Object(o) if o.get("deny").is_some_and(Value::is_string) => {
            let why = o.get("deny").and_then(Value::as_str).unwrap_or_default();
            return Ok(error(&id, DECLINED, &capped(why)));
        }
        Value::Object(o) => {
            for (k, a) in o
                .get("answers")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let Some(text) = a.as_str() else { continue };
                if let Some((qid, _)) = pairs.iter().find(|(qid, q)| qid == k || q == k) {
                    answers.insert(qid.clone(), json!({"answers": [capped(text)]}));
                }
            }
        }
        _ => {}
    }
    if answers.is_empty() {
        return Err(AdapterError::Protocol(
            "the answer names none of the questions asked".into(),
        ));
    }
    Ok(result(&id, json!({"answers": answers})))
}
