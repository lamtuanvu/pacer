//! The pure fold of `protocol.jsonl` lines into Codex driver state.
//!
//! Must not fail: an unknown or malformed line yields no events. The state is
//! checkpointed as JSON, so it stays small: ids of open requests, counters,
//! token totals and at most [`TEXT_MAX`] bytes of the turn's message text.

use super::respond::{ServerRequest, classify};
use pacer_exec::driver::{
    AgentEvent, Coverage, Dir, DriverState, JournalLine, ProgressKind, RequestId, RequestKind,
    TurnStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The message text kept per turn.
const TEXT_MAX: usize = 64 * 1024;
/// Pacer's requests remembered while unanswered.
const OUT_MAX: usize = 64;
/// Questions kept per open request, and the text kept per question.
const QUESTIONS_MAX: usize = 16;
const QUESTION_TEXT_MAX: usize = 2_000;
/// The longest summary kept in an event.
const SUMMARY_MAX: usize = 2_000;

/// The capability pacer asks for in `initialize`.
pub const EXPERIMENTAL_API: &str = "experimentalApi";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Fold {
    /// The turn in flight as the wrapper reads it for `interrupt`: the JSON
    /// array `[threadId, turnId]`, empty until `turn/start` is answered.
    #[serde(default)]
    pub turn: String,
    /// The Codex turn id of the turn in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub turns: u64,
    /// The thread id: the harness session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Whether the last `initialize` pacer sent asked for `experimentalApi`.
    #[serde(default)]
    pub asked_experimental: bool,
    /// Whether the server accepted `experimentalApi`: `None` before the
    /// `initialize` response, `Some(false)` when only the retry without it
    /// succeeded (questions are then final-text only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<bool>,
    /// Pacer's requests awaiting a response: id key -> method.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub out: BTreeMap<String, String>,
    /// The agent's requests awaiting an answer: id key -> `question`,
    /// `permission` or `drift`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub open: BTreeMap<String, String>,
    /// The questions of each open user-input request: `[{id, question}]`.
    /// Answers are rebuilt from these.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub questions: BTreeMap<String, Vec<Value>>,
    /// A `turn/interrupt` was sent during the current turn.
    #[serde(default)]
    pub interrupted: bool,
    /// The agent message item the deltas belong to, and its text so far.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The text of the turn's last completed `agentMessage` item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The thread's token totals from `thread/tokenUsage/updated`, and the
    /// totals when the current turn started.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub total: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub base: BTreeMap<String, u64>,
    /// The last error notification of the turn that will not be retried:
    /// `(category, message)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<(String, String)>,
    /// The report (R43b): the last turn's final message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// The thread was resumed: its token totals may include earlier
    /// attempts until a first total is seen before a turn (F2).
    #[serde(default)]
    pub resumed: bool,
    /// Approval requests that arrived under `never`.
    #[serde(default)]
    pub anomalies: u64,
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

/// A JSON-RPC id as a map key. Strings stay as they are; numbers (and the
/// rare string starting with `#`) become `#` plus their JSON, so `5` and
/// `"5"` never collide.
pub fn id_key(v: &Value) -> String {
    match v {
        Value::String(s) if !s.starts_with('#') => s.clone(),
        other => format!("#{other}"),
    }
}

/// The id [`id_key`] was made from.
pub fn id_value(key: &str) -> Value {
    match key.strip_prefix('#') {
        Some(json) => serde_json::from_str(json).unwrap_or(Value::Null),
        None => Value::String(key.to_string()),
    }
}

fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => text[..at].to_string(),
        None => text.to_string(),
    }
}

fn push_text(fold: &mut Fold, text: &str) {
    let room = TEXT_MAX.saturating_sub(fold.text.len());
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

/// What pacer wrote to the app-server.
fn decode_in(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let id = msg.get("id");
    match (str_of(msg, "method"), id) {
        (Some(method), Some(id)) => {
            match method {
                "initialize" => {
                    fold.asked_experimental = msg
                        .get("params")
                        .and_then(|p| p.get("capabilities"))
                        .and_then(|c| c.get(EXPERIMENTAL_API))
                        == Some(&Value::Bool(true));
                }
                "turn/start" => {
                    fold.turns += 1;
                    fold.turn.clear();
                    fold.turn_id = None;
                    fold.interrupted = false;
                    fold.item.clear();
                    fold.text.clear();
                    fold.message = None;
                    fold.error = None;
                    fold.base = fold.total.clone();
                }
                "turn/interrupt" => fold.interrupted = true,
                "thread/resume" => fold.resumed = true,
                _ => {}
            }
            if fold.out.len() < OUT_MAX {
                fold.out.insert(id_key(id), method.to_string());
            }
            vec![]
        }
        (None, Some(id)) => {
            let key = id_key(id);
            fold.questions.remove(&key);
            match fold.open.remove(&key) {
                Some(_) => vec![AgentEvent::RequestResolved {
                    id: RequestId(id.clone()),
                }],
                None => vec![],
            }
        }
        _ => vec![],
    }
}

/// What the app-server wrote.
fn decode_out(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    if !msg.is_object() || msg.get("_raw").is_some() || msg.get("_oversize").is_some() {
        fold.malformed += 1;
        return vec![];
    }
    let params = msg.get("params").unwrap_or(&Value::Null);
    match (str_of(msg, "method"), msg.get("id")) {
        (Some(method), Some(id)) => request(method, id, params, fold),
        (None, Some(id)) => response(id, msg, fold),
        (Some(method), None) => notification(method, params, fold),
        (None, None) => vec![],
    }
}

/// The response to one of pacer's requests.
fn response(id: &Value, msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let Some(method) = fold.out.remove(&id_key(id)) else {
        return vec![];
    };
    let Some(result) = msg.get("result") else {
        return vec![];
    };
    match method.as_str() {
        "initialize" => {
            fold.experimental = Some(fold.asked_experimental);
            fold.version = str_of(result, "userAgent").and_then(version_of);
            vec![]
        }
        "thread/start" | "thread/resume" => {
            let thread = result
                .get("thread")
                .and_then(|t| str_of(t, "id"))
                .or_else(|| str_of(result, "threadId"));
            if let Some(thread) = thread {
                fold.session = Some(thread.to_string());
            }
            fold.model = str_of(result, "model")
                .or_else(|| result.get("thread").and_then(|t| str_of(t, "model")))
                .map(str::to_string);
            let capabilities = if fold.experimental == Some(true) {
                vec![EXPERIMENTAL_API.to_string()]
            } else {
                vec![]
            };
            vec![AgentEvent::SessionStarted {
                id: fold.session.clone().unwrap_or_default(),
                model: fold.model.clone(),
                capabilities,
            }]
        }
        "turn/start" => {
            let turn = result
                .get("turn")
                .and_then(|t| str_of(t, "id"))
                .or_else(|| str_of(result, "turnId"));
            if let Some(turn) = turn {
                set_turn(fold, turn);
            }
            vec![]
        }
        _ => vec![],
    }
}

fn set_turn(fold: &mut Fold, turn: &str) {
    fold.turn_id = Some(turn.to_string());
    fold.turn = match &fold.session {
        Some(thread) => json!([thread, turn]).to_string(),
        None => String::new(),
    };
}

/// The version in a `userAgent` such as `codex_cli_rs/0.173.0 (Mac OS 15.5.0; arm64) ...`.
fn version_of(agent: &str) -> Option<String> {
    let after = agent.split_once('/').map_or(agent, |(_, v)| v);
    let v: String = after
        .chars()
        .take_while(|c| !c.is_whitespace())
        .take(64)
        .collect();
    (!v.is_empty()).then_some(v)
}

/// A request from the app-server. Approvals are declined by the wrapper and
/// journaled as an anomaly; user input is a question; anything else is
/// drift, refused with a JSON-RPC error.
fn request(method: &str, id: &Value, params: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let key = id_key(id);
    let rid = RequestId(id.clone());
    match classify(method) {
        ServerRequest::Question => {
            let kept = kept_questions(params);
            let summary = cut(
                &kept
                    .iter()
                    .filter_map(|q| str_of(q, "question"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                SUMMARY_MAX,
            );
            fold.open.insert(key.clone(), "question".into());
            fold.questions.insert(key, kept);
            vec![AgentEvent::Request {
                id: rid,
                kind: RequestKind::Question,
                summary,
            }]
        }
        ServerRequest::Approval => {
            fold.anomalies += 1;
            fold.open.insert(key, "permission".into());
            vec![
                AgentEvent::Request {
                    id: rid,
                    kind: RequestKind::Permission,
                    summary: format!("anomaly: {method}"),
                },
                AgentEvent::Warning {
                    category: "anomaly".into(),
                    text: format!(
                        "codex sent {method} under approvalPolicy never; pacer declined it"
                    ),
                },
            ]
        }
        ServerRequest::Unknown => {
            // Operator-visible text: no control characters (F6).
            let method: String = cut(method, 200)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            fold.open.insert(key, "drift".into());
            vec![
                AgentEvent::Request {
                    id: rid,
                    kind: RequestKind::Permission,
                    summary: format!("drift: unsupported server request {method}"),
                },
                AgentEvent::Warning {
                    category: "drift".into(),
                    text: format!("codex sent the unsupported request {method}; pacer refused it"),
                },
            ]
        }
    }
}

/// `[{id, question}]` of a user-input request, capped. Entries without a
/// string id cannot be answered and are dropped.
fn kept_questions(params: &Value) -> Vec<Value> {
    params
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let id = str_of(q, "id")?;
            let text = str_of(q, "question").or_else(|| str_of(q, "header"))?;
            Some(json!({"id": cut(id, 200), "question": cut(text, QUESTION_TEXT_MAX)}))
        })
        .take(QUESTIONS_MAX)
        .collect()
}

fn progress(kind: ProgressKind) -> Vec<AgentEvent> {
    vec![AgentEvent::Progress { kind }]
}

fn item_kind(item: &Value) -> Option<ProgressKind> {
    match str_of(item, "type")? {
        "agentMessage" | "reasoning" => Some(ProgressKind::Text),
        "plan" | "todoList" => Some(ProgressKind::Plan),
        "commandExecution"
        | "fileChange"
        | "mcpToolCall"
        | "webSearch"
        | "dynamicToolCall"
        | "collabAgentToolCall"
        | "imageView"
        | "local_shell_call"
        | "apply_patch"
        | "mcp_tool_call"
        | "web_search_call" => Some(ProgressKind::Tool),
        _ => None,
    }
}

fn notification(method: &str, params: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    match method {
        "item/agentMessage/delta" => {
            let Some(delta) = str_of(params, "delta") else {
                return vec![];
            };
            let item = str_of(params, "itemId").unwrap_or("");
            if item != fold.item {
                fold.item = cut(item, 200);
                fold.text.clear();
            }
            push_text(fold, delta);
            progress(ProgressKind::Text)
        }
        "item/started" | "item/completed" => {
            let item = params.get("item").unwrap_or(&Value::Null);
            if method == "item/completed"
                && str_of(item, "type") == Some("agentMessage")
                && let Some(text) = str_of(item, "text")
            {
                fold.message = Some(cut(text, TEXT_MAX));
            }
            item_kind(item).map(progress).unwrap_or_default()
        }
        "turn/plan/updated" => progress(ProgressKind::Plan),
        "turn/started" => {
            if fold.turn_id.is_none()
                && let Some(turn) = params.get("turn").and_then(|t| str_of(t, "id"))
            {
                set_turn(fold, turn);
            }
            vec![]
        }
        "thread/tokenUsage/updated" => {
            let usage = params.get("tokenUsage").unwrap_or(&Value::Null);
            let total = tokens(usage.get("total").unwrap_or(usage));
            if !total.is_empty() {
                fold.total = total;
            }
            vec![]
        }
        "error" => {
            let err = params.get("error").unwrap_or(&Value::Null);
            let category = category(err.get("codexErrorInfo"));
            let message = cut(str_of(err, "message").unwrap_or(""), SUMMARY_MAX);
            if params.get("willRetry").and_then(Value::as_bool) == Some(true) {
                vec![AgentEvent::Retry {
                    category,
                    delay_ms: 0,
                }]
            } else {
                fold.error = Some((category, message));
                vec![]
            }
        }
        "serverRequest/resolved" => {
            let Some(id) = params.get("requestId") else {
                return vec![];
            };
            let key = id_key(id);
            fold.questions.remove(&key);
            match fold.open.remove(&key) {
                Some(_) => vec![AgentEvent::RequestResolved {
                    id: RequestId(id.clone()),
                }],
                None => vec![],
            }
        }
        "turn/completed" => turn_completed(params, fold),
        _ => vec![],
    }
}

/// Token counts of a usage object: the 0.173.0 `turn.tokenUsage` and the
/// `thread/tokenUsage/updated` breakdown share these names (UNVERIFIED for
/// the latter, S1.20 report).
fn tokens(usage: &Value) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for (key, field) in [
        ("input", "inputTokens"),
        ("cache_read", "cachedInputTokens"),
        ("output", "outputTokens"),
        ("reasoning", "reasoningOutputTokens"),
        ("total", "totalTokens"),
    ] {
        if let Some(n) = usage.get(field).and_then(Value::as_u64) {
            out.insert(key.to_string(), n);
        }
    }
    out
}

/// A stable category for `codexErrorInfo`, which is a string (`"usageLimitExceeded"`)
/// or a one-key object (`{"httpConnectionFailed": {...}}`).
fn category(info: Option<&Value>) -> String {
    let name = match info {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Object(o)) => o.keys().next().map_or("error", String::as_str),
        _ => "error",
    };
    match name {
        "usageLimitExceeded" => "usage_limit".into(),
        "contextWindowExceeded" => "context_window".into(),
        other => {
            let mut out = String::new();
            for c in other.chars().take(64) {
                if c.is_ascii_uppercase() {
                    out.push('_');
                    out.push(c.to_ascii_lowercase());
                } else if c.is_ascii_alphanumeric() || c == '_' {
                    out.push(c);
                }
            }
            if out.is_empty() { "error".into() } else { out }
        }
    }
}

/// `turn/completed`: usage (`codex-app-server@1`), then the end of the turn.
/// A completion for another turn is ignored. Any request still open is
/// resolved: the turn that asked has ended.
fn turn_completed(params: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let turn = params.get("turn").unwrap_or(&Value::Null);
    let id = str_of(turn, "id");
    if let (Some(id), Some(current)) = (id, &fold.turn_id)
        && id != current
    {
        return vec![];
    }
    let mut events = Vec::new();
    fold.questions.clear();
    for (key, _) in std::mem::take(&mut fold.open) {
        events.push(AgentEvent::RequestResolved {
            id: RequestId(id_value(&key)),
        });
    }
    let own = tokens(turn.get("tokenUsage").unwrap_or(&Value::Null));
    let from_turn = own.contains_key("input") && own.contains_key("output");
    // On a resumed thread with no total seen before this turn, the thread's
    // totals may include earlier attempts: not a measurement of this one.
    let unknown_base = !from_turn && fold.resumed && fold.base.is_empty();
    let used = if from_turn {
        own
    } else {
        fold.total
            .iter()
            .map(|(k, v)| (k.clone(), v.saturating_sub(*fold.base.get(k).unwrap_or(&0))))
            .collect()
    };
    if !used.is_empty() {
        let measured = !unknown_base && used.contains_key("input") && used.contains_key("output");
        events.push(AgentEvent::Usage {
            tokens: used,
            cost: None,
            coverage: if measured {
                Coverage::Measured
            } else {
                Coverage::Partial
            },
        });
        fold.base = fold.total.clone();
    }
    let own_text = (!fold.text.is_empty()).then(|| fold.text.clone());
    let text = fold.message.clone().or(own_text);
    let status = match str_of(turn, "status").unwrap_or("completed") {
        "completed" => TurnStatus::Completed,
        "interrupted" => TurnStatus::Interrupted,
        _ => {
            // The error text is the failure detail, never the report.
            let err = turn.get("error").filter(|e| e.is_object());
            let (category, detail) = match (err, &fold.error) {
                (Some(e), _) => (
                    category(e.get("codexErrorInfo")),
                    cut(str_of(e, "message").unwrap_or(""), SUMMARY_MAX),
                ),
                (None, Some((c, m))) => (c.clone(), m.clone()),
                (None, None) => ("error".into(), String::new()),
            };
            let detail = if detail.is_empty() {
                "the codex turn failed".into()
            } else {
                detail
            };
            TurnStatus::Failed {
                category,
                text: detail,
            }
        }
    };
    fold.report = text.clone();
    fold.interrupted = false;
    fold.turn.clear();
    fold.turn_id = None;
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

/// The report (R43b): the last turn's last `agentMessage`, else the text
/// streamed so far.
pub fn report(st: &DriverState) -> Option<String> {
    let fold: Fold = serde_json::from_value(st.0.clone()).unwrap_or_default();
    fold.report
        .or(fold.message)
        .or_else(|| (!fold.text.is_empty()).then_some(fold.text))
}

/// Whether questions reach pacer only through the final-text heuristic
/// (R41): the server refused `experimentalApi`.
pub fn questions_final_text_only(st: &DriverState) -> bool {
    st.0.get("experimental") == Some(&Value::Bool(false))
}
