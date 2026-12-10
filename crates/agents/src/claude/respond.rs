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

use super::decode::Fold;
use pacer_exec::driver::{AdapterError, DriverState, PermissionProfile};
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

/// The longest human reply pacer forwards.
const REPLY_MAX: usize = 64 * 1024;

fn capped(text: &str) -> String {
    match text.char_indices().nth(REPLY_MAX) {
        Some((cut, _)) => text[..cut].to_string(),
        None => text.to_string(),
    }
}

fn allow_answers(questions: Value, answers: Map<String, Value>) -> Value {
    // Built from scratch: exactly `behavior` and `updatedInput{questions,
    // answers}`. Never `updatedPermissions`, `interrupt` or a mode change.
    json!({
        "behavior": "allow",
        "updatedInput": {"questions": questions, "answers": answers},
    })
}

/// The permission result that answers every question of an
/// `AskUserQuestion` input with `answer`: allow, with the questions echoed and
/// an `answers` map keyed by question text (the Agent SDK's shape;
/// UNVERIFIED against the installed CLI, see the S1.19 report).
pub fn question_answers(input: &Value, answer: &str) -> Value {
    let questions = input.get("questions").cloned().unwrap_or_else(|| json!([]));
    let answers: Map<String, Value> = texts(&questions)
        .into_iter()
        .map(|q| (q, Value::from(capped(answer))))
        .collect();
    allow_answers(questions, answers)
}

fn texts(questions: &Value) -> Vec<String> {
    questions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| q.get("question").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// The human's reply as plain text: a string, or the values of an
/// `answers` map.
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

/// The trait-level answer, which cannot see the fold: it can only ever
/// *deny*, carrying the human's reply as the message (the model reads it
/// either way). Nothing from `value` but the reply text reaches the wire, so
/// this path can never allow a tool or change a permission rule. An allow
/// with an `answers` map goes through [`answer_open`], which checks the fold.
pub fn answer_message(request_id: &str, value: &Value) -> Value {
    let message = match reply_text(value) {
        Some(reply) => format!("The user answered: {}", capped(&reply)),
        None => "pacer could not answer this request".into(),
    };
    deny(&Value::from(request_id), None, &message)
}

/// The answer to an open `AskUserQuestion` in the fold `st`, rebuilt from
/// scratch (F1):
/// - a string answers every question with that text;
/// - `{"answers": {question: text}}` keeps only string answers to questions
///   the CLI asked;
/// - `{"deny": text}` declines with that message.
///
/// The result is either `allow` with only `updatedInput{questions, answers}`
/// (the questions come from the fold, not the caller) or `deny` with a
/// message. A request id that is not an open AskUserQuestion is refused.
pub fn answer_open(
    st: &DriverState,
    request_id: &str,
    value: &Value,
) -> Result<Value, AdapterError> {
    let fold: Fold = serde_json::from_value(st.0.clone()).unwrap_or_default();
    let questions = match (fold.open.get(request_id), fold.questions.get(request_id)) {
        (Some(kind), Some(q)) if kind == "question" => q.clone(),
        _ => {
            return Err(AdapterError::Protocol(format!(
                "{request_id} is not an open AskUserQuestion"
            )));
        }
    };
    let id = Value::from(request_id);
    let asked = texts(&questions);
    let answers: Map<String, Value> = match value {
        Value::String(reply) => asked
            .iter()
            .map(|q| (q.clone(), Value::from(capped(reply))))
            .collect(),
        Value::Object(o) if o.get("deny").is_some_and(Value::is_string) => {
            let why = o.get("deny").and_then(Value::as_str).unwrap_or_default();
            return Ok(deny(&id, None, &capped(why)));
        }
        Value::Object(o) => o
            .get("answers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(q, _)| asked.contains(q))
            .filter_map(|(q, a)| a.as_str().map(|a| (q.clone(), Value::from(capped(a)))))
            .collect(),
        _ => Map::new(),
    };
    if answers.is_empty() {
        return Err(AdapterError::Protocol(
            "the answer names none of the questions asked".into(),
        ));
    }
    Ok(response(&id, allow_answers(questions, answers)))
}
