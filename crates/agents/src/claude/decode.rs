//! The pure fold of `protocol.jsonl` lines into Claude driver state.
//!
//! Must not fail: an unknown or malformed line yields no events. The state is
//! checkpointed as JSON, so it stays small: ids of open requests, counters and
//! at most [`TEXT_MAX`] bytes of the current turn's text.

use super::respond::{ASK_USER_QUESTION, question_text};
use pacer_exec::driver::{
    AgentEvent, Coverage, Dir, DriverState, JournalLine, ProgressKind, RequestId, RequestKind,
    TurnStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The fallback report text kept per turn (the `result` carries the whole
/// answer; this covers a turn that ends without one).
const TEXT_MAX: usize = 64 * 1024;
/// Outbound control requests remembered while unanswered.
const OUT_MAX: usize = 64;
/// The serialized `questions` kept per open question; past it only the
/// question texts are kept.
const QUESTIONS_MAX: usize = 16 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Fold {
    /// The turn in flight, `t<n>`; the wrapper reads it for `interrupt`.
    #[serde(default)]
    pub turn: String,
    #[serde(default)]
    pub turns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Capabilities from the `initialize` response and `system/init`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// The CLI's own requests awaiting an answer: request id -> kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub open: BTreeMap<String, String>,
    /// The `questions` of each open AskUserQuestion, capped at
    /// [`QUESTIONS_MAX`] bytes; answers are rebuilt from these.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub questions: BTreeMap<String, Value>,
    /// Pacer's control requests awaiting the CLI's response: id -> subtype.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub out: BTreeMap<String, String>,
    /// An interrupt was sent during the current turn.
    #[serde(default)]
    pub interrupted: bool,
    /// Assistant text of the current turn, capped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default)]
    pub results: u64,
    /// The last `result` text (the report, R43b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// Lines that were not JSON objects.
    #[serde(default)]
    pub malformed: u64,
}

impl Fold {
    pub fn load(st: &mut DriverState) -> Self {
        serde_json::from_value(std::mem::take(&mut st.0)).unwrap_or_default()
    }

    pub fn store(&self, st: &mut DriverState) {
        st.0 = serde_json::to_value(self).unwrap_or(Value::Null);
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn id_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn push_text(fold: &mut Fold, text: &str) {
    let room = TEXT_MAX.saturating_sub(fold.text.len());
    if room == 0 {
        return;
    }
    let mut end = text.len().min(room);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    fold.text.push_str(&text[..end]);
}

pub(super) fn decode(line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent> {
    let mut fold = Fold::load(st);
    let events = match line.dir {
        Dir::In => decode_in(&line.msg, &mut fold),
        Dir::Out => decode_out(&line.msg, &mut fold),
    };
    fold.store(st);
    events
}

/// What pacer wrote to the CLI.
fn decode_in(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    match str_of(msg, "type") {
        Some("user") => {
            fold.turns += 1;
            fold.turn = format!("t{}", fold.turns);
            fold.interrupted = false;
            fold.text.clear();
            vec![]
        }
        Some("control_request") => {
            let id = msg.get("request_id").map(id_key).unwrap_or_default();
            let subtype = msg
                .get("request")
                .and_then(|r| str_of(r, "subtype"))
                .unwrap_or("")
                .to_string();
            if subtype == "interrupt" {
                fold.interrupted = true;
            }
            if fold.out.len() < OUT_MAX {
                fold.out.insert(id, subtype);
            }
            vec![]
        }
        Some("control_response") => {
            let Some(id) = msg.get("response").and_then(|r| r.get("request_id")) else {
                return vec![];
            };
            fold.questions.remove(&id_key(id));
            match fold.open.remove(&id_key(id)) {
                Some(_) => vec![AgentEvent::RequestResolved {
                    id: RequestId(id.clone()),
                }],
                None => vec![],
            }
        }
        _ => vec![],
    }
}

/// What the CLI wrote.
fn decode_out(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    if !msg.is_object() || msg.get("_raw").is_some() || msg.get("_oversize").is_some() {
        fold.malformed += 1;
        return vec![];
    }
    if let Some(session) = str_of(msg, "session_id") {
        fold.session = Some(session.to_string());
    }
    match str_of(msg, "type") {
        Some("system") => system(msg, fold),
        Some("assistant") => assistant(msg, fold),
        Some("user") => tool_results(msg),
        Some("stream_event") => stream_event(msg),
        Some("control_request") => request(msg, fold),
        Some("control_cancel_request") => {
            let Some(id) = msg.get("request_id") else {
                return vec![];
            };
            fold.questions.remove(&id_key(id));
            match fold.open.remove(&id_key(id)) {
                Some(_) => vec![AgentEvent::RequestResolved {
                    id: RequestId(id.clone()),
                }],
                None => vec![],
            }
        }
        Some("control_response") => {
            control_response(msg, fold);
            vec![]
        }
        Some("result") => result(msg, fold),
        _ => vec![],
    }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn add_capabilities(fold: &mut Fold, caps: Vec<String>) {
    for cap in caps {
        if !fold.capabilities.contains(&cap) && fold.capabilities.len() < 64 {
            fold.capabilities.push(cap);
        }
    }
}

fn system(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    match str_of(msg, "subtype") {
        Some("init") => {
            fold.version = str_of(msg, "claude_code_version").map(str::to_string);
            fold.model = str_of(msg, "model").map(str::to_string);
            add_capabilities(fold, strings(msg.get("capabilities")));
            vec![AgentEvent::SessionStarted {
                id: fold.session.clone().unwrap_or_default(),
                model: fold.model.clone(),
                capabilities: fold.capabilities.clone(),
            }]
        }
        // `system/api_retry{error}` (headless docs): `error` is the category
        // (`rate_limit`, `billing_error`, ...), `retry_delay_ms` the wait.
        Some("api_retry") => {
            let category = match msg.get("error") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(o)) => o
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                _ => "unknown".into(),
            };
            let delay_ms = ["retry_delay_ms", "delay_ms"]
                .iter()
                .find_map(|k| msg.get(*k).and_then(Value::as_u64))
                .unwrap_or(0);
            vec![AgentEvent::Retry { category, delay_ms }]
        }
        _ => vec![],
    }
}

fn assistant(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let Some(content) = msg
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return vec![];
    };
    // A subagent's text is not the answer.
    let subagent = msg.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
    let mut events = Vec::new();
    for block in content {
        match str_of(block, "type") {
            Some("text") => {
                if let Some(text) = str_of(block, "text")
                    && !subagent
                {
                    push_text(fold, text);
                }
                events.push(AgentEvent::Progress {
                    kind: ProgressKind::Text,
                });
            }
            Some("tool_use") => events.push(AgentEvent::Progress {
                kind: if str_of(block, "name") == Some("TodoWrite") {
                    ProgressKind::Plan
                } else {
                    ProgressKind::Tool
                },
            }),
            _ => {}
        }
    }
    events
}

fn tool_results(msg: &Value) -> Vec<AgentEvent> {
    let any = msg
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|c| c.iter().any(|b| str_of(b, "type") == Some("tool_result")));
    if any {
        vec![AgentEvent::Progress {
            kind: ProgressKind::Tool,
        }]
    } else {
        vec![]
    }
}

/// `--include-partial-messages` deltas: text only counts as progress.
fn stream_event(msg: &Value) -> Vec<AgentEvent> {
    let delta = msg
        .get("event")
        .filter(|e| str_of(e, "type") == Some("content_block_delta"))
        .and_then(|e| e.get("delta"));
    match delta {
        Some(d)
            if str_of(d, "type") == Some("text_delta")
                && d.get("text").is_some_and(Value::is_string) =>
        {
            vec![AgentEvent::Progress {
                kind: ProgressKind::Text,
            }]
        }
        _ => vec![],
    }
}

fn request(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let id = msg.get("request_id").cloned().unwrap_or(Value::Null);
    let req = msg.get("request").unwrap_or(&Value::Null);
    let subtype = str_of(req, "subtype").unwrap_or("");
    let (kind, summary) = if subtype == "can_use_tool" {
        let tool = str_of(req, "tool_name").unwrap_or("tool");
        if tool == ASK_USER_QUESTION {
            let input = req.get("input").unwrap_or(&Value::Null);
            (RequestKind::Question, question_text(input))
        } else {
            (RequestKind::Permission, tool.to_string())
        }
    } else {
        // Drift (E14): the static responder answers it with an error.
        let what = if subtype.is_empty() {
            "unknown"
        } else {
            subtype
        };
        (
            RequestKind::Permission,
            format!("drift: unsupported control request {what}"),
        )
    };
    let tag = match kind {
        RequestKind::Question => "question",
        RequestKind::Permission => "permission",
    };
    if kind == RequestKind::Question {
        fold.questions.insert(
            id_key(&id),
            kept_questions(req.get("input").unwrap_or(&Value::Null)),
        );
    }
    fold.open.insert(id_key(&id), tag.into());
    vec![AgentEvent::Request {
        id: RequestId(id),
        kind,
        summary,
    }]
}

/// The questions as asked, or only their texts when they are too large.
fn kept_questions(input: &Value) -> Value {
    let questions = input.get("questions").cloned().unwrap_or_else(|| json!([]));
    if questions.to_string().len() <= QUESTIONS_MAX {
        return questions;
    }
    Value::Array(
        questions
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|q| q.get("question").and_then(Value::as_str))
            .take(16)
            .map(|q| json!({"question": q.chars().take(2_000).collect::<String>()}))
            .collect(),
    )
}

fn control_response(msg: &Value, fold: &mut Fold) {
    let Some(resp) = msg.get("response") else {
        return;
    };
    let Some(id) = resp.get("request_id") else {
        return;
    };
    if fold.out.remove(&id_key(id)).as_deref() == Some("initialize")
        && let Some(body) = resp.get("response")
    {
        add_capabilities(fold, strings(body.get("capabilities")));
    }
}

fn count(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

/// `result`: usage (`claude-sdk@1`, measured when input and output are both
/// present), then the end of the turn. Any request still open is resolved:
/// the turn that asked has ended.
fn result(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    fold.questions.clear();
    for (id, _) in std::mem::take(&mut fold.open) {
        events.push(AgentEvent::RequestResolved {
            id: RequestId(Value::String(id)),
        });
    }
    let usage = msg.get("usage").unwrap_or(&Value::Null);
    let mut tokens = BTreeMap::new();
    for (key, field) in [
        ("input", "input_tokens"),
        ("output", "output_tokens"),
        ("cache_read", "cache_read_input_tokens"),
        ("cache_write", "cache_creation_input_tokens"),
    ] {
        if let Some(n) = count(usage, field) {
            tokens.insert(key.to_string(), n);
        }
    }
    if let Some(n) = usage
        .get("output_tokens_details")
        .and_then(|d| count(d, "thinking_tokens"))
    {
        tokens.insert("reasoning".into(), n);
    }
    if let Some(n) = count(msg, "num_turns") {
        tokens.insert("turns".into(), n);
    }
    let cost = msg.get("total_cost_usd").and_then(Value::as_f64);
    if !tokens.is_empty() || cost.is_some() {
        let measured = tokens.contains_key("input") && tokens.contains_key("output");
        events.push(AgentEvent::Usage {
            tokens,
            cost,
            coverage: if measured {
                Coverage::Measured
            } else {
                Coverage::Partial
            },
        });
    }
    let is_error = msg.get("is_error").and_then(Value::as_bool) == Some(true);
    if is_error {
        for error in msg["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let line = error.trim();
            let lower = line.to_ascii_lowercase();
            let prefix = "no conversation found with session id";
            let offset = if lower.starts_with("error:") { 6 } else { 0 };
            let line = line[offset..].trim_start();
            if line.to_ascii_lowercase().starts_with(prefix) {
                let tail = &line[prefix.len()..];
                let tail = tail.strip_prefix(':').unwrap_or(tail);
                // The TS diagnostic requires whitespace before the exact id.
                if tail.starts_with(char::is_whitespace) {
                    let id = tail.trim().strip_suffix('.').unwrap_or(tail.trim());
                    if !id.is_empty() && !id.chars().any(char::is_whitespace) {
                        events.push(AgentEvent::ResumeRefused {
                            session_id: id.into(),
                        });
                    }
                }
            }
        }
    }
    let subtype = str_of(msg, "subtype").unwrap_or("");
    let errored = is_error || (!subtype.is_empty() && subtype != "success");
    let own = (!fold.text.is_empty()).then(|| fold.text.clone());
    let result_text = str_of(msg, "result")
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    // An error result's text is the failure detail, never the report: the
    // report is the turn's own text, as in TypeScript.
    let detail = result_text.clone().or_else(|| own.clone());
    let text = if errored { own } else { result_text.or(own) };
    let stop = str_of(msg, "stop_reason").unwrap_or("");
    let status = if fold.interrupted && (is_error || subtype != "success") {
        TurnStatus::Interrupted
    } else if stop == "refusal" {
        TurnStatus::Refused
    } else if stop == "max_tokens" {
        TurnStatus::MaxTokens
    } else if errored {
        let category = match subtype {
            "error_max_turns" => "max_turns",
            "error_max_budget_usd" => "max_budget",
            "error_during_execution" => "execution",
            _ => "error",
        };
        TurnStatus::Failed {
            category: category.into(),
            text: detail.unwrap_or_default(),
        }
    } else {
        TurnStatus::Completed
    };
    fold.results += 1;
    fold.report = text.clone();
    fold.interrupted = false;
    fold.text.clear();
    events.push(AgentEvent::TurnEnded {
        status,
        final_text: text,
    });
    events
}

/// Fold a whole journal (a reattach, or a test).
pub fn fold_journal<'a>(
    lines: impl IntoIterator<Item = &'a JournalLine>,
) -> (DriverState, Vec<AgentEvent>) {
    let mut st = DriverState::default();
    let mut events = Vec::new();
    for line in lines {
        events.extend(decode(line, &mut st));
    }
    (st, events)
}

/// The report (R43b): the final text of the last `result`, else the last
/// turn's assistant text.
pub fn report(st: &DriverState) -> Option<String> {
    let fold: Fold = serde_json::from_value(st.0.clone()).unwrap_or_default();
    fold.report
        .or_else(|| (!fold.text.is_empty()).then_some(fold.text))
}
