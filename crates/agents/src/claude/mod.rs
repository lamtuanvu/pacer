//! The Claude driver (design §3.6): the `claude` CLI's stream-json input and
//! output with the control protocol that the Agent SDK wraps.
//!
//! Wire shape, recorded from Claude Code 2.1.332 by the TypeScript assistant
//! (`src/assistant/claude-control-turn.ts`) and ported here:
//! - pacer to CLI: `control_request{request_id, request:{subtype}}` with
//!   `initialize` and `interrupt`; `user` messages; `control_response` answers
//!   to the CLI's own `can_use_tool` requests.
//! - CLI to pacer: `control_response`, `control_request` `can_use_tool`, and
//!   the stream-json events `system` (`init`, `api_retry`, ...), `assistant`,
//!   `user`, `stream_event` and `result`.
//!
//! The control protocol is not publicly documented; what this build could not
//! confirm from the recordings is listed in the S1.19 report as UNVERIFIED.

mod argv;
mod check;
mod decode;
mod done;
mod respond;
#[cfg(test)]
mod tests;

pub use argv::{PERMISSION_MODE, launch_argv};
pub use check::{
    HarnessCheck, INTERRUPT_RECEIPT_CAPABILITY, TESTED_MAX, TESTED_MIN, harness_check,
};
pub use decode::{Fold, fold_journal, report};
pub use done::{CUT_OFF_WARNING, DONE_GRACE_CAP, DoneRule, DoneStep, Outcome, done_grace};
pub use respond::{
    ASK_USER_QUESTION, AUTONOMOUS_DENIAL, answer_message, answer_open, question_answers,
    question_text, respond,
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
pub const DRIVER_ID: &str = "claude";
/// The `attempt_usage.extractor` id for usage from `result` (R43a).
pub const USAGE_EXTRACTOR: &str = "claude-sdk@1";
/// The executors this driver runs.
pub const EXECUTORS: [&str; 2] = ["claude-code", "claude"];

#[derive(Debug, Clone)]
pub struct ClaudeDriver {
    /// How long `open` waits for the `initialize` response.
    pub open_timeout: Duration,
}

impl Default for ClaudeDriver {
    fn default() -> Self {
        Self {
            open_timeout: Duration::from_secs(60),
        }
    }
}

impl ClaudeDriver {
    /// Answer the open AskUserQuestion `req` in the fold `st` (F1): refused
    /// unless it is one; the answer is rebuilt by [`answer_open`].
    pub fn answer_open(
        &self,
        ch: &mut dyn Channel,
        st: &DriverState,
        req: &RequestId,
        a: &Answer,
    ) -> Result<(), AdapterError> {
        let Some(id) = req.0.as_str() else {
            return Err(AdapterError::Protocol(
                "a claude request id is a string".into(),
            ));
        };
        let msg = answer_open(st, id, &a.value)?;
        ch.write(&msg)
    }
}

/// A `control_request` pacer originates.
pub fn control_request(request_id: &str, request: Value) -> Value {
    json!({"type": "control_request", "request_id": request_id, "request": request})
}

/// The `user` message that starts a turn.
pub fn user_message(text: &str) -> Value {
    json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "text", "text": text}]},
    })
}

fn session_id(spec: &SessionSpec) -> Option<&str> {
    match spec {
        SessionSpec::New { id } => id.as_deref(),
        SessionSpec::Resume { id } => Some(id),
    }
}

impl AgentDriver for ClaudeDriver {
    fn id(&self) -> DriverId {
        DriverId(DRIVER_ID.into())
    }

    /// Any Claude Code runs: a version outside the tested range or without
    /// the receipt capability is "uncertain" ([`harness_check`]), not refused.
    fn supports(&self, r: &RunnerSpec, _probe: &HarnessProbe) -> Support {
        if EXECUTORS.contains(&r.executor.as_str()) {
            Support::Yes
        } else {
            Support::No(format!(
                "the claude driver runs claude-code, not {}",
                r.executor
            ))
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
                "the claude driver launches attempts with the autonomous profile only".into(),
            ));
        }
        // A new session gets its id here, so the attempt records it before
        // the agent runs and a later attempt can resume it.
        let session = match &a.session {
            SessionSpec::New { id: None } => SessionSpec::New {
                id: Some(uuid::Uuid::new_v4().to_string()),
            },
            other => other.clone(),
        };
        let argv = launch_argv("claude", &session, r.model.as_deref())?;
        Ok(LaunchSpec {
            argv,
            env: BTreeMap::new(),
            profile: a.launch.profile.clone(),
            session,
        })
    }

    /// `initialize` with no SDK hooks. `system/init` arrives only after the
    /// first user message (recorded 2.1.332), so the handshake is the
    /// `initialize` response. A permission request that arrives meanwhile is
    /// answered from the profile, as the wrapper would.
    fn open(&self, ch: &mut dyn Channel, s: &LaunchSpec) -> Result<SessionRef, AdapterError> {
        let id = ch.next_id();
        ch.write(&control_request(
            &id,
            json!({"subtype": "initialize", "hooks": {}}),
        ))?;
        let deadline = Instant::now() + self.open_timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(AdapterError::Timeout);
            }
            let Some(msg) = ch.read(left)? else {
                continue;
            };
            if let Some(reply) = respond(&msg, &s.profile) {
                ch.write(&reply)?;
                continue;
            }
            if msg.get("type").and_then(Value::as_str) != Some("control_response") {
                continue;
            }
            let response = msg.get("response").unwrap_or(&Value::Null);
            if response.get("request_id").and_then(Value::as_str) != Some(id.as_str()) {
                continue;
            }
            if response.get("subtype").and_then(Value::as_str) == Some("error") {
                let why = response
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("initialize was refused");
                return Err(AdapterError::Protocol(format!("claude initialize: {why}")));
            }
            return Ok(SessionRef {
                id: session_id(&s.session).unwrap_or_default().to_string(),
            });
        }
    }

    fn send_turn(
        &self,
        ch: &mut dyn Channel,
        _s: &SessionRef,
        input: &TurnInput,
    ) -> Result<TurnRef, AdapterError> {
        ch.write(&user_message(&input.text))?;
        Ok(TurnRef { id: ch.next_id() })
    }

    /// Without the fold this can only deny, carrying the human's reply
    /// ([`answer_message`]). Runners answer questions with
    /// [`ClaudeDriver::answer_open`], which checks the request is an open
    /// AskUserQuestion and rebuilds the allow from scratch.
    fn answer(
        &self,
        ch: &mut dyn Channel,
        req: &RequestId,
        a: &Answer,
    ) -> Result<(), AdapterError> {
        let Some(id) = req.0.as_str() else {
            return Err(AdapterError::Protocol(
                "a claude request id is a string".into(),
            ));
        };
        ch.write(&answer_message(id, &a.value))
    }

    fn interrupt(&self, ch: &mut dyn Channel, _t: &TurnRef) -> Result<(), AdapterError> {
        let id = ch.next_id();
        ch.write(&control_request(&id, json!({"subtype": "interrupt"})))
    }

    /// Nothing to send: stream-json input ends when stdin closes.
    fn close(&self, _ch: &mut dyn Channel) {}

    fn decode(&self, line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent> {
        decode::decode(line, st)
    }

    fn respond_static(&self, msg: &Value, p: &PermissionProfile) -> Option<Value> {
        respond(msg, p)
    }
}
