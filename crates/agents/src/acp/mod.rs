//! The ACP driver (design §3.6): pacer is an Agent Client Protocol client of
//! `opencode acp` and `grok agent stdio` over JSON-RPC 2.0 on stdio.
//!
//! Pacer offers the agent nothing: `initialize` advertises no file system and
//! no terminal, and `session/new` carries no MCP servers. Permission requests
//! are answered inside the wrapper from the profile ([`respond`]). Cursor is
//! ACP-listed, but its argv is not verified in this build, so the runner stays
//! excluded (R11, [`CURSOR_EXCLUDED`]).
//!
//! What this build could not confirm is listed in the S1.21 report as
//! UNVERIFIED: the shapes come from the TypeScript assistant's recordings of
//! opencode 2.2.3 (`src/assistant/acp-turn.ts`) and the public ACP spec.

mod argv;
mod decode;
mod respond;
#[cfg(test)]
mod tests;

pub use argv::{
    CURSOR, CURSOR_EXCLUDED, GROK, OPENCODE, OPENCODE_CONFIG_ENV, OPENCODE_QUESTION_ENV,
    configured_model, cwd_of, launch_argv, launch_env, merge_opencode_config,
};
pub use decode::{Fold, fold_journal, report};
pub use respond::{ALLOWED_KINDS, PERMISSION_METHOD, cancelled, permission_reply, respond};

use pacer_exec::driver::{
    AdapterError, AgentDriver, AgentEvent, Answer, AttemptPlan, Channel, DriverId, DriverState,
    HarnessProbe, JournalLine, LaunchSpec, PermissionProfile, RequestId, RunnerSpec, SessionRef,
    SessionSpec, Support, TaskView, TurnInput, TurnRef,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The registry key and `launch.json` `driver` value.
pub const DRIVER_ID: &str = "acp";
/// The `attempt_usage.extractor` id (R43a): partial coverage.
pub const USAGE_EXTRACTOR: &str = "acp@1";
/// The ACP protocol version pacer speaks.
pub const PROTOCOL_VERSION: u64 = 1;
/// The executors this driver runs.
pub const EXECUTORS: [&str; 2] = [OPENCODE, GROK];

#[derive(Debug)]
pub struct AcpDriver {
    /// How long each handshake step waits for its response.
    pub step_timeout: Duration,
    /// Set by `interrupt` (after `session/cancel`): every later permission
    /// request is answered `cancelled`. One driver serves one attempt in the
    /// wrapper, so the flag needs no reset.
    cancelling: AtomicBool,
}

impl Default for AcpDriver {
    fn default() -> Self {
        Self {
            step_timeout: Duration::from_secs(60),
            cancelling: AtomicBool::new(false),
        }
    }
}

/// A JSON-RPC request pacer originates.
pub fn rpc_request(id: &str, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// A JSON-RPC notification pacer originates.
pub fn rpc_notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

/// `initialize`: protocol 1, no file system and no terminal.
pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": {"readTextFile": false, "writeTextFile": false},
            "terminal": false,
        },
        "clientInfo": {"name": "pacer", "version": "1"},
    })
}

/// `session/new` and `session/load` carry no MCP servers.
pub fn session_params(cwd: &str, session: Option<&str>) -> Value {
    let mut params = json!({"cwd": cwd, "mcpServers": []});
    if let Some(id) = session {
        params["sessionId"] = id.into();
    }
    params
}

/// The `session/prompt` request for one turn.
pub fn prompt_request(id: &str, session: &str, text: &str) -> Value {
    rpc_request(
        id,
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
    )
}

enum Reply {
    Result(Value),
    Error(String),
}

impl AcpDriver {
    /// Send one request and wait for its response. Agent requests that
    /// arrive meanwhile are answered from the profile, as the wrapper would.
    fn call(
        &self,
        ch: &mut dyn Channel,
        s: &LaunchSpec,
        method: &str,
        params: Value,
    ) -> Result<Reply, AdapterError> {
        let id = ch.next_id();
        ch.write(&rpc_request(&id, method, params))?;
        let deadline = Instant::now() + self.step_timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(AdapterError::Timeout);
            }
            let Some(msg) = ch.read(left)? else {
                continue;
            };
            if let Some(reply) = respond(&msg, &s.profile, self.cancelling.load(Ordering::SeqCst)) {
                ch.write(&reply)?;
                continue;
            }
            if msg.get("method").is_some() || msg.get("id").and_then(Value::as_str) != Some(&id) {
                continue;
            }
            return Ok(match msg.get("error") {
                Some(e) => Reply::Error(
                    e.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("the agent refused the request")
                        .chars()
                        .take(500)
                        .collect(),
                ),
                None => Reply::Result(msg.get("result").cloned().unwrap_or(Value::Null)),
            });
        }
    }

    fn new_session(
        &self,
        ch: &mut dyn Channel,
        s: &LaunchSpec,
        cwd: &str,
    ) -> Result<String, AdapterError> {
        match self.call(ch, s, "session/new", session_params(cwd, None))? {
            Reply::Result(r) => r
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 512)
                .map(str::to_string)
                .ok_or_else(|| {
                    AdapterError::Protocol("acp session/new returned no session".into())
                }),
            Reply::Error(why) => Err(AdapterError::Protocol(format!("acp session/new: {why}"))),
        }
    }

    /// opencode takes its model from a session config option; check the
    /// agent took it (`acp-turn.ts`).
    fn set_model(
        &self,
        ch: &mut dyn Channel,
        s: &LaunchSpec,
        session: &str,
        model: &str,
    ) -> Result<(), AdapterError> {
        let params = json!({"sessionId": session, "configId": "model", "value": model});
        match self.call(ch, s, "session/set_config_option", params)? {
            Reply::Result(r) => {
                let current = r
                    .get("configOptions")
                    .and_then(Value::as_array)
                    .and_then(|o| {
                        o.iter()
                            .find(|o| o.get("id").and_then(Value::as_str) == Some("model"))
                    })
                    .and_then(|o| o.get("currentValue"))
                    .and_then(Value::as_str);
                if current == Some(model) {
                    Ok(())
                } else {
                    Err(AdapterError::Protocol(format!(
                        "acp model is {}, wanted {model}",
                        current.unwrap_or("unset")
                    )))
                }
            }
            Reply::Error(why) => Err(AdapterError::Protocol(format!(
                "acp session/set_config_option: {why}"
            ))),
        }
    }
}

impl AgentDriver for AcpDriver {
    fn id(&self) -> DriverId {
        DriverId(DRIVER_ID.into())
    }

    fn supports(&self, r: &RunnerSpec, _probe: &HarnessProbe) -> Support {
        match r.executor.as_str() {
            e if EXECUTORS.contains(&e) => Support::Yes,
            CURSOR => Support::No(CURSOR_EXCLUDED.into()),
            other => Support::No(format!(
                "the acp driver runs opencode and grok, not {other}"
            )),
        }
    }

    fn launch(
        &self,
        t: &TaskView,
        r: &RunnerSpec,
        a: &AttemptPlan,
    ) -> Result<LaunchSpec, AdapterError> {
        if !matches!(a.launch.profile, PermissionProfile::Autonomous) {
            return Err(AdapterError::Protocol(
                "the acp driver launches attempts with the autonomous profile only".into(),
            ));
        }
        if r.executor == CURSOR {
            return Err(AdapterError::Protocol(CURSOR_EXCLUDED.into()));
        }
        let model = r.model.as_deref();
        let argv = launch_argv(&r.executor, &t.cwd, model)?.ok_or_else(|| {
            AdapterError::Protocol(format!("the acp driver does not run {}", r.executor))
        })?;
        if let SessionSpec::Resume { id } | SessionSpec::New { id: Some(id) } = &a.session
            && (id.is_empty() || id.len() > 512 || id.chars().any(char::is_control))
        {
            return Err(AdapterError::Protocol(
                "acp session id is not acceptable".into(),
            ));
        }
        Ok(LaunchSpec {
            argv,
            env: launch_env(
                &r.executor,
                model,
                r.account_env.get(OPENCODE_CONFIG_ENV).map(String::as_str),
            )?,
            profile: a.launch.profile.clone(),
            session: a.session.clone(),
        })
    }

    /// `initialize`, then `session/load` when resuming and the agent offers
    /// it (a refusal falls back to `session/new`), else `session/new`. The
    /// returned id is the agent's own: a new session cannot be named in
    /// advance.
    fn open(&self, ch: &mut dyn Channel, s: &LaunchSpec) -> Result<SessionRef, AdapterError> {
        let cwd = cwd_of(&s.argv)
            .ok_or_else(|| AdapterError::Protocol("acp argv carries no working directory".into()))?
            .to_string();
        let init = match self.call(ch, s, "initialize", initialize_params())? {
            Reply::Result(r) => r,
            Reply::Error(why) => {
                return Err(AdapterError::Protocol(format!("acp initialize: {why}")));
            }
        };
        let version = init.get("protocolVersion").and_then(Value::as_u64);
        if version != Some(PROTOCOL_VERSION) {
            return Err(AdapterError::Protocol(format!(
                "acp protocol version {} is not supported (pacer speaks {PROTOCOL_VERSION})",
                version.map_or("missing".to_string(), |v| v.to_string())
            )));
        }
        let can_load = init
            .get("agentCapabilities")
            .and_then(|c| c.get("loadSession"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut session = None;
        if let SessionSpec::Resume { id } = &s.session
            && can_load
            && let Reply::Result(_) =
                self.call(ch, s, "session/load", session_params(&cwd, Some(id)))?
        {
            session = Some(id.clone());
        }
        let session = match session {
            Some(id) => id,
            None => self.new_session(ch, s, &cwd)?,
        };
        if s.argv.first().is_some_and(|p| p.ends_with(OPENCODE))
            && let Some(model) =
                configured_model(std::env::var(OPENCODE_CONFIG_ENV).ok().as_deref())
        {
            self.set_model(ch, s, &session, &model)?;
        }
        Ok(SessionRef { id: session })
    }

    fn send_turn(
        &self,
        ch: &mut dyn Channel,
        s: &SessionRef,
        input: &TurnInput,
    ) -> Result<TurnRef, AdapterError> {
        let id = ch.next_id();
        ch.write(&prompt_request(&id, &s.id, &input.text))?;
        Ok(TurnRef { id: s.id.clone() })
    }

    /// ACP has no question request: a turn that ends with a question is a
    /// final-text question (R41) and its answer is the next `send_turn`. A
    /// permission request left to the service is answered `cancelled`,
    /// never selected, whatever the answer.
    fn answer(
        &self,
        ch: &mut dyn Channel,
        req: &RequestId,
        _a: &Answer,
    ) -> Result<(), AdapterError> {
        if !(req.0.is_string() || req.0.is_i64() || req.0.is_u64()) {
            return Err(AdapterError::Protocol(
                "an acp request id is a string or an integer".into(),
            ));
        }
        ch.write(&cancelled(&req.0))
    }

    /// `session/cancel`, a notification keyed by the session id (the turn
    /// ref). From then on every permission request is answered `cancelled`
    /// ([`respond`]). Requests already open in the fold are cancelled by
    /// [`AcpDriver::cancel_open`].
    fn interrupt(&self, ch: &mut dyn Channel, t: &TurnRef) -> Result<(), AdapterError> {
        self.cancelling.store(true, Ordering::SeqCst);
        if t.id.is_empty() {
            return Ok(());
        }
        ch.write(&rpc_notification(
            "session/cancel",
            json!({"sessionId": t.id}),
        ))
    }

    /// Nothing to send: an ACP agent exits when its stdin closes.
    fn close(&self, _ch: &mut dyn Channel) {}

    fn decode(&self, line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent> {
        decode::decode(line, st)
    }

    fn respond_static(&self, msg: &Value, p: &PermissionProfile) -> Option<Value> {
        respond(msg, p, self.cancelling.load(Ordering::SeqCst))
    }
}

impl AcpDriver {
    /// E17 for a caller that has the fold (the service): `session/cancel`,
    /// then every open permission or drift request answered from scratch. A
    /// request id that is not open in the fold is never answered.
    pub fn cancel_open(
        &self,
        ch: &mut dyn Channel,
        st: &DriverState,
    ) -> Result<usize, AdapterError> {
        let mut copy = st.clone();
        let fold = Fold::load(&mut copy);
        self.interrupt(
            ch,
            &TurnRef {
                id: fold.turn.clone(),
            },
        )?;
        let mut n = 0;
        for (key, kind) in &fold.open {
            let Ok(id) = serde_json::from_str::<Value>(key) else {
                continue;
            };
            let reply = if kind == "permission" {
                cancelled(&id)
            } else {
                respond::error(&id, -32601, "pacer does not support this request")
            };
            ch.write(&reply)?;
            n += 1;
        }
        Ok(n)
    }
}
