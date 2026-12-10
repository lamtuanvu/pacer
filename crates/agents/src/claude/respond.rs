//! The static responder (runs inside the wrapper) and the answers the service
//! sends for questions.
//!
//! Autonomous profile, no wider than today (R3-B1): Claude runs with
//! `bypassPermissions`, so a `can_use_tool` request reaches pacer only for
//! what bypass mode still prompts for (explicit `ask` rules, critical-path
//! `rm`, `requiresUserInteraction` MCP tools, connector transfers, access
//! outside the working directories). Today's `--dangerously-skip-permissions`
//! launch has no permission host, so all of those are denied. The one
//! exception is `AskUserQuestion`, which becomes a Question for the human.
//! Every other inbound control request fails closed with an error response.

use pacer_exec::driver::PermissionProfile;
use serde_json::{Map, Value, json};

pub const ASK_USER_QUESTION: &str = "AskUserQuestion";

/// The message Claude sees for a denied tool.
pub const AUTONOMOUS_DENIAL: &str = "pacer runs this task unattended: a tool that still asks for permission is denied (autonomous profile)";
const ASK_DENIAL: &str = "pacer ask mode allows only the host-issued pacer MCP tools";

/// The longest question summary kept in an event.
const SUMMARY_MAX: usize = 2_000;

fn response(request_id: &Value, body: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request_id, "response": body},
    })
}

fn deny(request_id: &Value, tool_use_id: Option<&Value>, message: &str) -> Value {
    let mut body = Map::new();
    body.insert("behavior".into(), "deny".into());
    body.insert("message".into(), message.into());
    if let Some(t) = tool_use_id.filter(|t| t.is_string()) {
        body.insert("toolUseID".into(), t.clone());
    }
    response(request_id, Value::Object(body))
}

/// An answer to a `can_use_tool` request that needs no service, or `None`
/// for a question (left open for the human) and for anything that is not an
/// inbound control request.
pub fn respond(msg: &Value, profile: &PermissionProfile) -> Option<Value> {
    if msg.get("type").and_then(Value::as_str) != Some("control_request") {
        return None;
    }
    let request_id = msg.get("request_id").cloned().unwrap_or(Value::Null);
    let request = msg.get("request").unwrap_or(&Value::Null);
    let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("");
    if subtype != "can_use_tool" {
        // Unknown inbound control (E14): fail closed, never left hanging.
        let what = if subtype.is_empty() {
            "unknown"
        } else {
            subtype
        };
        return Some(json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": format!("pacer does not support the control request {what}"),
            },
        }));
    }
    let tool = request
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_use_id = request.get("tool_use_id");
    match profile {
        PermissionProfile::Autonomous if tool == ASK_USER_QUESTION => None,
        PermissionProfile::Autonomous => Some(deny(&request_id, tool_use_id, AUTONOMOUS_DENIAL)),
        PermissionProfile::Ask(p) if !tool.is_empty() && p.allows_claude_tool(tool) => {
            let input = request
                .get("input")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut body = Map::new();
            body.insert("behavior".into(), "allow".into());
            body.insert("updatedInput".into(), input);
            if let Some(t) = tool_use_id.filter(|t| t.is_string()) {
                body.insert("toolUseID".into(), t.clone());
            }
            Some(response(&request_id, Value::Object(body)))
        }
        PermissionProfile::Ask(_) => Some(deny(&request_id, tool_use_id, ASK_DENIAL)),
    }
}

/// The text of an `AskUserQuestion` input: every question, one per line.
pub fn question_text(input: &Value) -> String {
    let mut text = input
        .get("questions")
        .and_then(Value::as_array)
        .map(|qs| {
            qs.iter()
                .filter_map(|q| q.get("question").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if let Some((cut, _)) = text.char_indices().nth(SUMMARY_MAX) {
        text.truncate(cut);
    }
    text
}

/// The permission result that answers every question of an
/// `AskUserQuestion` input with `answer`: allow, with the questions echoed and
/// an `answers` map keyed by question text (the Agent SDK's shape;
/// UNVERIFIED against the installed CLI, see the S1.19 report).
pub fn question_answers(input: &Value, answer: &str) -> Value {
    let questions = input.get("questions").cloned().unwrap_or_else(|| json!([]));
    let answers: Map<String, Value> = questions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| q.get("question").and_then(Value::as_str))
        .map(|q| (q.to_string(), Value::from(answer)))
        .collect();
    json!({
        "behavior": "allow",
        "updatedInput": {"questions": questions, "answers": answers},
    })
}

/// The service's answer to the CLI's request `request_id`.
/// - An object with `behavior` is the permission result itself (for example
///   from [`question_answers`]).
/// - A string is the human's reply. Without the question's input there is no
///   `answers` map to build, so the tool is denied with the reply as its
///   message: the model reads the reply either way.
/// - Anything else is denied.
pub fn answer_message(request_id: &str, value: &Value) -> Value {
    let id = Value::from(request_id);
    match value {
        Value::Object(o) if o.contains_key("behavior") => response(&id, value.clone()),
        Value::String(reply) => deny(&id, None, &format!("The user answered: {reply}")),
        _ => deny(&id, None, "pacer could not answer this request"),
    }
}
