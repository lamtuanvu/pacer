//! The Codex driver (design §3.6): `codex app-server`, JSON-RPC 2.0 as JSONL
//! on stdio without the `jsonrpc` field.
//!
//! - Open: `initialize{clientInfo, capabilities:{experimentalApi:true}}` (once
//!   more without the capability if that is refused), `initialized`, then
//!   `thread/start{approvalPolicy:"never", sandbox:"danger-full-access"}` or
//!   `thread/resume{threadId, ...}`. The response must report the same
//!   settings, or the attempt is refused.
//! - Turn: `turn/start{threadId, input}`; progress from `item/*` and
//!   `turn/plan/updated`; the end from `turn/completed`.
//! - Requests: approvals are declined in the wrapper and journaled as
//!   anomalies; both user-input methods are questions; anything else gets a
//!   JSON-RPC error.
//! - Usage `codex-app-server@1`; interrupt `turn/interrupt{threadId, turnId}`.
//!
//! The method names and shapes come from the app-server docs and the
//! TypeScript driver (`src/assistant/codex-turn.ts`, recorded with
//! codex-cli 0.167.2 and 0.173.0). What this build could not confirm against
//! the installed Codex is listed in the S1.20 report as UNVERIFIED.

mod argv;
mod check;
mod decode;
mod respond;
#[cfg(test)]
mod tests;

pub use argv::{launch_argv, model_of};
pub use check::{
    FINAL_TEXT_ONLY, HarnessCheck, TESTED_MAX, TESTED_MIN, final_text_question, harness_check,
};
pub use decode::{
    EXPERIMENTAL_API, Fold, fold_journal, id_key, id_value, questions_final_text_only, report,
};
pub use respond::{
    APPROVAL_POLICY, COMMAND_APPROVAL, DECLINED, FILE_APPROVAL, LEGACY_EXEC_APPROVAL,
    LEGACY_PATCH_APPROVAL, MCP_ELICITATION, METHOD_NOT_FOUND, PERMISSIONS_APPROVAL, SANDBOX,
    ServerRequest, USER_INPUT_METHODS, answer_message, answer_open, assert_autonomous, classify,
    respond,
};

use pacer_exec::driver::{
    AdapterError, AgentDriver, AgentEvent, Answer, AttemptPlan, Channel, DriverId, DriverState,
    HarnessProbe, JournalLine, LaunchSpec, PermissionProfile, RequestId, RunnerSpec, SessionRef,
    SessionSpec, Support, TaskView, TurnInput, TurnRef,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The registry key and `launch.json` `driver` value.
pub const DRIVER_ID: &str = "codex-app-server";
/// The `attempt_usage.extractor` id for usage from `turn/completed` and
/// `thread/tokenUsage/updated` (R43a).
pub const USAGE_EXTRACTOR: &str = "codex-app-server@1";
/// The executors this driver runs.
pub const EXECUTORS: [&str; 1] = ["codex"];

#[derive(Debug, Clone)]
pub struct CodexDriver {
    /// How long `open` waits for each handshake response.
    pub open_timeout: Duration,
}

impl Default for CodexDriver {
    fn default() -> Self {
        Self {
            open_timeout: Duration::from_secs(60),
        }
    }
}

/// A request pacer originates.
pub fn request(id: &str, method: &str, params: Value) -> Value {
    json!({"id": id, "method": method, "params": params})
}

/// The `initialize` request; `experimental` asks for `experimentalApi`.
pub fn initialize(id: &str, experimental: bool) -> Value {
    let capabilities = if experimental {
        json!({EXPERIMENTAL_API: true})
    } else {
        json!({})
    };
    request(
        id,
        "initialize",
        json!({
            "clientInfo": {"name": "pacer", "title": "pacer", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": capabilities,
        }),
    )
}

/// `thread/start` or `thread/resume` with the autonomous settings.
pub fn open_thread(id: &str, session: &SessionSpec, model: Option<&str>) -> Value {
    let mut params = json!({"approvalPolicy": APPROVAL_POLICY, "sandbox": SANDBOX});
    if let Some(model) = model {
        params["model"] = model.into();
    }
    match session {
        SessionSpec::Resume { id: thread } => {
            params["threadId"] = thread.as_str().into();
            request(id, "thread/resume", params)
        }
        SessionSpec::New { .. } => request(id, "thread/start", params),
    }
}

/// The `turn/start` request.
pub fn turn_start(id: &str, thread: &str, text: &str) -> Value {
    request(
        id,
        "turn/start",
        json!({"threadId": thread, "input": [{"type": "text", "text": text}]}),
    )
}

/// The `[threadId, turnId]` a [`TurnRef`] carries (the fold's `turn`).
pub fn turn_of(turn: &TurnRef) -> Option<(String, String)> {
    let pair: Vec<String> = serde_json::from_str(&turn.id).ok()?;
    match pair.as_slice() {
        [thread, turn] if !thread.is_empty() && !turn.is_empty() => {
            Some((thread.clone(), turn.clone()))
        }
        _ => None,
    }
}

/// A thread id pacer passes on: non-empty, at most 512 bytes, no control
/// characters or whitespace.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= crate::program::ARGV_TOKEN_MAX
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// What `wait_for` got back.
enum Reply {
    Result(Value),
    Error(String),
}

impl CodexDriver {
    /// Answer the open question `req` in the fold `st`: refused unless it is
    /// one; the answer is rebuilt by [`answer_open`].
    pub fn answer_open(
        &self,
        ch: &mut dyn Channel,
        st: &DriverState,
        req: &RequestId,
        a: &Answer,
    ) -> Result<(), AdapterError> {
        let msg = answer_open(st, &req.0, &a.value)?;
        ch.write(&msg)
    }

    /// Wait for the response to `id`, answering any server request meanwhile
    /// from the profile, as the wrapper would.
    fn wait_for(&self, ch: &mut dyn Channel, id: &str) -> Result<Reply, AdapterError> {
        let deadline = Instant::now() + self.open_timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(AdapterError::Timeout);
            }
            let Some(msg) = ch.read(left)? else {
                continue;
            };
            if let Some(reply) = respond(&msg) {
                ch.write(&reply)?;
                continue;
            }
            if msg.get("method").is_some() || msg.get("id").and_then(Value::as_str) != Some(id) {
                continue;
            }
            if let Some(result) = msg.get("result") {
                return Ok(Reply::Result(result.clone()));
            }
            let why = msg
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("the request was refused");
            return Ok(Reply::Error(why.chars().take(500).collect()));
        }
    }
}

impl AgentDriver for CodexDriver {
    fn id(&self) -> DriverId {
        DriverId(DRIVER_ID.into())
    }

    /// Any Codex runs: a version outside the tested range, or a server that
    /// refuses `experimentalApi`, is "uncertain" ([`harness_check`]).
    fn supports(&self, r: &RunnerSpec, _probe: &HarnessProbe) -> Support {
        if EXECUTORS.contains(&r.executor.as_str()) {
            Support::Yes
        } else {
            Support::No(format!("the codex driver runs codex, not {}", r.executor))
        }
    }

    fn launch(
        &self,
        _t: &TaskView,
        r: &RunnerSpec,
        a: &AttemptPlan,
    ) -> Result<LaunchSpec, AdapterError> {
        if !matches!(a.launch.profile, PermissionProfile::Autonomous) {
            return Err(AdapterError::Protocol(
                "the codex driver launches attempts with the autonomous profile only".into(),
            ));
        }
        // Codex names a new thread itself; the attempt records it after
        // `open` (`harness-session`).
        let session = match &a.session {
            SessionSpec::New { .. } => SessionSpec::New { id: None },
            SessionSpec::Resume { id } if plain_id(id) => a.session.clone(),
            SessionSpec::Resume { id } => {
                return Err(AdapterError::Protocol(format!(
                    "codex thread id {id:?} is not a plain token"
                )));
            }
        };
        Ok(LaunchSpec {
            argv: launch_argv("codex", r.model.as_deref())?,
            env: BTreeMap::new(),
            profile: a.launch.profile.clone(),
            session,
        })
    }

    fn open(&self, ch: &mut dyn Channel, s: &LaunchSpec) -> Result<SessionRef, AdapterError> {
        let mut accepted = false;
        for experimental in [true, false] {
            let id = ch.next_id();
            ch.write(&initialize(&id, experimental))?;
            match self.wait_for(ch, &id)? {
                Reply::Result(_) => {
                    accepted = true;
                    break;
                }
                // Refused with the capability: once more without it, and
                // questions fall back to the final text (R41).
                Reply::Error(_) if experimental => {}
                Reply::Error(why) => {
                    return Err(AdapterError::Protocol(format!("codex initialize: {why}")));
                }
            }
        }
        if !accepted {
            return Err(AdapterError::Protocol("codex initialize failed".into()));
        }
        ch.write(&json!({"method": "initialized"}))?;
        let id = ch.next_id();
        let msg = open_thread(&id, &s.session, model_of(&s.argv).as_deref());
        let method = msg["method"].as_str().unwrap_or("thread/start").to_string();
        ch.write(&msg)?;
        let opened = match self.wait_for(ch, &id)? {
            Reply::Result(r) => r,
            Reply::Error(why) => {
                return Err(AdapterError::Protocol(format!("codex {method}: {why}")));
            }
        };
        assert_autonomous(&opened)?;
        let thread = opened
            .get("thread")
            .and_then(|t| t.get("id"))
            .or_else(|| opened.get("threadId"))
            .and_then(Value::as_str)
            .filter(|t| plain_id(t))
            .ok_or_else(|| {
                AdapterError::Protocol(format!("codex {method} returned no thread id"))
            })?;
        if let SessionSpec::Resume { id } = &s.session
            && id != thread
        {
            return Err(AdapterError::Protocol(format!(
                "codex resumed thread {thread}, not {id}"
            )));
        }
        Ok(SessionRef {
            id: thread.to_string(),
        })
    }

    fn send_turn(
        &self,
        ch: &mut dyn Channel,
        s: &SessionRef,
        input: &TurnInput,
    ) -> Result<TurnRef, AdapterError> {
        if !plain_id(&s.id) {
            return Err(AdapterError::Protocol(
                "a codex turn needs the thread id".into(),
            ));
        }
        let id = ch.next_id();
        ch.write(&turn_start(&id, &s.id, &input.text))?;
        // The turn id arrives in the response; the fold records it.
        Ok(TurnRef::default())
    }

    /// Without the fold this can only decline, carrying the human's reply
    /// ([`answer_message`]). Runners answer questions with
    /// [`CodexDriver::answer_open`].
    fn answer(
        &self,
        ch: &mut dyn Channel,
        req: &RequestId,
        a: &Answer,
    ) -> Result<(), AdapterError> {
        if !(req.0.is_string() || req.0.is_i64() || req.0.is_u64()) {
            return Err(AdapterError::Protocol(
                "a codex request id is a string or an integer".into(),
            ));
        }
        ch.write(&answer_message(&req.0, &a.value))
    }

    /// `turn/interrupt{threadId, turnId}` for the turn in flight. Before the
    /// `turn/start` response there is no turn to name: the wrapper's stop
    /// then goes on to its signals.
    fn interrupt(&self, ch: &mut dyn Channel, t: &TurnRef) -> Result<(), AdapterError> {
        let Some((thread, turn)) = turn_of(t) else {
            return Err(AdapterError::Protocol("no codex turn in flight".into()));
        };
        let id = ch.next_id();
        ch.write(&request(
            &id,
            "turn/interrupt",
            json!({"threadId": thread, "turnId": turn}),
        ))
    }

    /// Nothing to send: the app-server's input ends when stdin closes.
    fn close(&self, _ch: &mut dyn Channel) {}

    fn decode(&self, line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent> {
        decode::decode(line, st)
    }

    /// Every profile gets the same answers: no profile accepts an approval.
    fn respond_static(&self, msg: &Value, _p: &PermissionProfile) -> Option<Value> {
        respond(msg)
    }
}
