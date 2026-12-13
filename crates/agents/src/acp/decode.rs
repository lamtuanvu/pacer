//! The pure fold of `protocol.jsonl` lines into ACP driver state.
//!
//! Must not fail: an unknown or malformed line yields no events. The state is
//! checkpointed as JSON, so it stays small: ids of open requests, counters
//! and at most [`TEXT_MAX`] bytes of the current turn's text.
//!
//! Chunks, tool calls and plans count only after pacer sent `session/prompt`:
//! `session/load` may replay earlier turns as updates (`acp-turn.ts`
//! `captureText`).

use super::respond::{PERMISSION_METHOD, permission_summary};
use pacer_exec::driver::{
    AgentEvent, Coverage, Dir, DriverState, JournalLine, ProgressKind, RequestId, RequestKind,
    TurnStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

const TEXT_MAX: usize = 64 * 1024;
const OUT_MAX: usize = 64;
const OPEN_MAX: usize = 64;
const DETAIL_MAX: usize = 2_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Fold {
    /// The session id once known; the wrapper reads it as the turn ref, which
    /// `session/cancel` needs.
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
    /// `agentCapabilities.loadSession` from the `initialize` response.
    #[serde(default)]
    pub load_session: bool,
    /// The session id of a `session/load` in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading: Option<String>,
    /// The agent's requests awaiting pacer's answer: id -> "permission" or
    /// "drift".
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub open: BTreeMap<String, String>,
    /// Pacer's requests awaiting the agent's response: id -> method.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub out: BTreeMap<String, String>,
    /// `session/cancel` was sent during the current turn.
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default)]
    pub capture: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The last turn's text (the report, R43b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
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

/// The JSON text of an id, so `"5"` and `5` stay different and the id can be
/// parsed back.
pub(super) fn id_key(v: &Value) -> String {
    v.to_string()
}

fn capped(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => text[..cut].to_string(),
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

/// What pacer wrote to the agent.
fn decode_in(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let id = msg.get("id").filter(|i| !i.is_null());
    match (str_of(msg, "method"), id) {
        (Some(method), Some(id)) => {
            if fold.out.len() < OUT_MAX {
                fold.out.insert(id_key(id), method.to_string());
            }
            let params = msg.get("params").unwrap_or(&Value::Null);
            match method {
                "session/prompt" => {
                    fold.turns += 1;
                    fold.interrupted = false;
                    fold.capture = true;
                    fold.text.clear();
                    if let Some(s) = str_of(params, "sessionId") {
                        fold.session = Some(s.to_string());
                        fold.turn = s.to_string();
                    }
                }
                "session/load" => {
                    fold.loading = str_of(params, "sessionId").map(str::to_string);
                }
                _ => {}
            }
            vec![]
        }
        (Some("session/cancel"), None) => {
            fold.interrupted = true;
            vec![]
        }
        // A response to the agent's own request.
        (None, Some(id)) => match fold.open.remove(&id_key(id)) {
            Some(_) => vec![AgentEvent::RequestResolved {
                id: RequestId(id.clone()),
            }],
            None => vec![],
        },
        _ => vec![],
    }
}

/// What the agent wrote.
fn decode_out(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    if !msg.is_object() || msg.get("_raw").is_some() || msg.get("_oversize").is_some() {
        fold.malformed += 1;
        return vec![];
    }
    let id = msg.get("id").filter(|i| !i.is_null());
    match (str_of(msg, "method"), id) {
        (Some(method), Some(id)) => request(method, id, msg, fold),
        (Some("session/update"), None) => update(msg, fold),
        (Some(_), None) => vec![],
        (None, Some(id)) => response(id, msg, fold),
        _ => vec![],
    }
}

fn request(method: &str, id: &Value, msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let (kind, summary) = if method == PERMISSION_METHOD {
        (
            "permission",
            permission_summary(msg.get("params").unwrap_or(&Value::Null)),
        )
    } else {
        (
            "drift",
            format!(
                "drift: unsupported ACP request {}",
                super::respond::clean(method)
            ),
        )
    };
    if fold.open.len() < OPEN_MAX {
        fold.open.insert(id_key(id), kind.to_string());
    }
    vec![AgentEvent::Request {
        id: RequestId(id.clone()),
        kind: RequestKind::Permission,
        summary,
    }]
}

fn num(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn update(msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let update = msg
        .get("params")
        .and_then(|p| p.get("update"))
        .unwrap_or(&Value::Null);
    match str_of(update, "sessionUpdate") {
        Some("agent_message_chunk") if fold.capture => {
            let text = update
                .get("content")
                .filter(|c| str_of(c, "type") == Some("text"))
                .and_then(|c| str_of(c, "text"))
                .unwrap_or("");
            if text.is_empty() {
                return vec![];
            }
            push_text(fold, text);
            vec![AgentEvent::Progress {
                kind: ProgressKind::Text,
            }]
        }
        Some("tool_call" | "tool_call_update") if fold.capture => vec![AgentEvent::Progress {
            kind: ProgressKind::Tool,
        }],
        Some("plan") if fold.capture => vec![AgentEvent::Progress {
            kind: ProgressKind::Plan,
        }],
        // Context window usage: partial coverage, cumulative (the last one
        // is the state of the session).
        Some("usage_update") => {
            let mut tokens = BTreeMap::new();
            for (key, name) in [("used", "context_used"), ("size", "context_size")] {
                if let Some(n) = num(update, key) {
                    tokens.insert(name.to_string(), n);
                }
            }
            let cost = update
                .get("cost")
                .and_then(|c| c.get("amount"))
                .and_then(Value::as_f64);
            if tokens.is_empty() && cost.is_none() {
                return vec![];
            }
            vec![AgentEvent::Usage {
                tokens,
                cost,
                coverage: Coverage::Partial,
            }]
        }
        _ => vec![],
    }
}

fn session_started(fold: &Fold, id: &str, loaded: bool) -> AgentEvent {
    // Never "rehydrates": no agent has been seen to restore a model-visible
    // transcript on `session/load`, so a resume replays the brief and
    // history (`acp-turn.ts:311-316`).
    let mut capabilities = vec!["acp".to_string()];
    if fold.load_session {
        capabilities.push("load_session".into());
    }
    if loaded {
        capabilities.push("session_loaded".into());
    }
    AgentEvent::SessionStarted {
        id: id.to_string(),
        model: fold.model.clone(),
        capabilities,
    }
}

fn model_of(result: &Value) -> Option<String> {
    let current = result
        .get("models")
        .and_then(|m| str_of(m, "currentModelId"))
        .map(str::to_string);
    current.or_else(|| {
        result
            .get("configOptions")?
            .as_array()?
            .iter()
            .find(|o| str_of(o, "id") == Some("model"))
            .and_then(|o| str_of(o, "currentValue"))
            .map(str::to_string)
    })
}

fn response(id: &Value, msg: &Value, fold: &mut Fold) -> Vec<AgentEvent> {
    let Some(method) = fold.out.remove(&id_key(id)) else {
        return vec![];
    };
    let failed = msg.get("error").is_some();
    let result = msg.get("result").unwrap_or(&Value::Null);
    match method.as_str() {
        "initialize" if !failed => {
            fold.load_session = result
                .get("agentCapabilities")
                .and_then(|c| c.get("loadSession"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(info) = result.get("agentInfo") {
                let name = str_of(info, "name").unwrap_or("");
                let version = str_of(info, "version").unwrap_or("");
                if !version.is_empty() {
                    fold.version = Some(capped(format!("{name} {version}").trim(), 128));
                }
            }
            vec![]
        }
        "session/new" if !failed => {
            let Some(session) = str_of(result, "sessionId").filter(|s| !s.is_empty()) else {
                return vec![];
            };
            fold.session = Some(session.to_string());
            fold.turn = session.to_string();
            fold.model = model_of(result).or_else(|| fold.model.take());
            vec![session_started(fold, session, false)]
        }
        "session/load" => {
            let session = fold.loading.take();
            match (failed, session) {
                (false, Some(session)) => {
                    fold.session = Some(session.clone());
                    fold.turn = session.clone();
                    fold.model = model_of(result).or_else(|| fold.model.take());
                    vec![session_started(fold, &session, true)]
                }
                _ => vec![],
            }
        }
        "session/set_config_option" if !failed => {
            if let Some(model) = model_of(result) {
                fold.model = Some(model);
            }
            vec![]
        }
        "session/prompt" => prompt_result(msg, result, failed, fold),
        _ => vec![],
    }
}

fn prompt_result(msg: &Value, result: &Value, failed: bool, fold: &mut Fold) -> Vec<AgentEvent> {
    fold.capture = false;
    let text = std::mem::take(&mut fold.text);
    let final_text = (!text.is_empty()).then_some(text.clone());
    fold.report = final_text.clone();
    let mut events = Vec::new();
    let status = if fold.interrupted {
        // After `session/cancel` any end of the prompt is the stop, whatever
        // the agent answered (error or `end_turn` included).
        TurnStatus::Interrupted
    } else if failed {
        let detail = msg
            .get("error")
            .and_then(|e| str_of(e, "message"))
            .unwrap_or("the agent returned an error");
        TurnStatus::Failed {
            category: "prompt_error".into(),
            text: capped(detail, DETAIL_MAX),
        }
    } else {
        if let Some(usage) = prompt_usage(result) {
            events.push(usage);
        }
        match str_of(result, "stopReason") {
            Some("end_turn") => TurnStatus::Completed,
            Some("max_tokens") => TurnStatus::MaxTokens,
            Some("refusal") => TurnStatus::Refused,
            Some("cancelled") => TurnStatus::Interrupted,
            Some("max_turn_requests") => TurnStatus::Failed {
                category: "max_turn_requests".into(),
                text: "the agent reached its maximum number of model requests".into(),
            },
            other => TurnStatus::Failed {
                category: "unknown_stop_reason".into(),
                text: capped(&format!("stopReason {}", other.unwrap_or("missing")), 128),
            },
        }
    };
    events.push(AgentEvent::TurnEnded { status, final_text });
    events
}

/// Per-turn usage from the `session/prompt` result, as `acp@1` partial
/// coverage.
fn prompt_usage(result: &Value) -> Option<AgentEvent> {
    let usage = result.get("usage")?;
    let mut tokens = BTreeMap::new();
    for (key, name) in [
        ("inputTokens", "input"),
        ("outputTokens", "output"),
        ("totalTokens", "total"),
        ("thoughtTokens", "reasoning"),
        ("cachedReadTokens", "cache_read"),
        ("cachedWriteTokens", "cache_write"),
    ] {
        if let Some(n) = num(usage, key) {
            tokens.insert(name.to_string(), n);
        }
    }
    (!tokens.is_empty()).then_some(AgentEvent::Usage {
        tokens,
        cost: None,
        coverage: Coverage::Partial,
    })
}

/// Fold a whole journal into a state and every event it means.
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

/// The report (R43b): the last turn's text.
pub fn report(st: &DriverState) -> Option<String> {
    let mut st = st.clone();
    Fold::load(&mut st).report
}
