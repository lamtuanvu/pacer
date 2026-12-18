//! The one place that decides how a command reaches the operations: the running service over
//! loopback HTTP, or the same native registry in-process. No verb talks to the network itself.
//!
//! The choice, in order (first match wins), is the order of the TypeScript `connectClient`:
//!
//! - an assistant grant, a work grant or a run grant: HTTP with that grant as bearer, never the
//!   token file;
//! - a strict-step enforcement read: in-process;
//! - the orchestrator or executor role without its grant: refused, no network call;
//! - `PACER_API=inprocess`: in-process;
//! - a safe token file and a service that answers `/health` within 300 ms: HTTP with the token;
//! - otherwise in-process, unless `PACER_PORT` was set (then the selected service is unavailable).
use crate::{env::CliEnv, error::CliError, roles};
use pacer_foundation::api::Code;
use serde_json::Value;
use std::time::Duration;

mod http;
mod local;
pub use local::call as local_call;
pub mod token;

pub use http::Http;

/// Planner-facing version of the protocol this client speaks.
pub const PROTOCOL: &str = "3.";

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
pub const LONG_TIMEOUT: Duration = Duration::from_secs(360);
const RENDER_TIMEOUT: Duration = Duration::from_secs(30);
const CHECK_TIMEOUT: Duration = Duration::from_secs(180);
const PLUGIN_RUN_TIMEOUT: Duration = Duration::from_secs(75);
/// One health probe waits this long; a refused connection ends at once, a slow answer (a host
/// under load) is asked for again up to `PROBE_TRIES` times.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const PROBE_TRIES: u32 = 3;

/// Operations that run long on the service side get a longer client timeout.
pub fn timeout_for(op: &str) -> Duration {
    match op {
        "assistant.selftest" | "assistant.ask" | "assistant.summarise" => LONG_TIMEOUT,
        "canvas.check.run" => CHECK_TIMEOUT,
        "canvas.comment.wait" | "task.wait" | "dispatch.wait" => Duration::from_secs(3005),
        "canvas.board.report" | "canvas.board.screenshot" | "canvas.board.set" => RENDER_TIMEOUT,
        "plugin.tool.call" | "plugin.command.run" => PLUGIN_RUN_TIMEOUT,
        _ => DEFAULT_TIMEOUT,
    }
}

/// Operations only a running service answers: it holds the plugin host, the sessions and the
/// desktop capture.
pub fn needs_service(op: &str) -> bool {
    matches!(
        op,
        "task.takeover"
            | "task.attach"
            | "plugin.tool.list"
            | "plugin.tool.call"
            | "plugin.command.run"
            | "canvas.board.report"
            | "canvas.board.screenshot"
            | "canvas.check.run"
    ) || op.starts_with("client.control.")
        || op.starts_with("desktop.")
        || op.starts_with("session.")
}

/// Read-only run and workflow operations a strict executor may read in-process.
pub const RUN_READ_OPS: [&str; 4] = ["run.get", "run.list", "workflow.list", "workflow.validate"];

#[derive(Debug, Clone)]
pub struct Hello {
    pub protocol: String,
    pub ops: Vec<String>,
}

enum Via {
    Http(Http),
    Local { env: Box<CliEnv> },
}

pub struct Client {
    via: Via,
    /// Diagnostics for stderr, such as the token mode warning.
    pub warnings: Vec<String>,
    cap: Option<Duration>,
}

/// How a caller bounds its calls: hook commands cap every call below their total budget.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub cap: Option<Duration>,
}

/// What kind of connection was chosen, for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Http,
    InProcess,
}

fn base(env: &CliEnv) -> Result<String, CliError> {
    match &env.port {
        crate::env::Port::Default => Ok(format!("http://127.0.0.1:{}", crate::env::DEFAULT_PORT)),
        crate::env::Port::Explicit(port) => Ok(format!("http://127.0.0.1:{port}")),
        crate::env::Port::Invalid(text) => Err(CliError::invalid(format!(
            "PACER_PORT must be a port from 1 to 65535, not `{text}`"
        ))),
    }
}

/// What `connect` says when `PACER_PORT` names a service that does not answer.
pub const SERVICE_UNAVAILABLE: &str = "The selected service is unavailable";

fn unavailable_service() -> CliError {
    CliError::new(Code::NotAllowed, SERVICE_UNAVAILABLE)
        .hint("Start pacer serve on the selected PACER_PORT; local fallback is disabled.")
}

/// Chooses and opens the connection for `op`.
pub fn connect(env: &CliEnv, op: &str, options: Options) -> Result<Client, CliError> {
    let with = |via, warnings| Client {
        via,
        warnings,
        cap: options.cap,
    };
    // 1 to 3: a grant is the bearer, over HTTP only.
    if let Some(grant) = env
        .assistant_grant
        .as_ref()
        .or(env.work_grant.as_ref())
        .or(env.run_grant.as_ref())
    {
        return Ok(with(
            Via::Http(Http::new(base(env)?, grant.clone())),
            Vec::new(),
        ));
    }
    // 4: strict-step enforcement reads stay in-process and read-only.
    // S1.8: this branch does not check `PACER_ENFORCEMENT_MODE=strict`, and does not resolve the
    // participant as the TypeScript `enforcementParticipantRead` does. It is harmless while none
    // of the four read operations is native (the in-process call answers `unknown_op`); whoever
    // makes one native must add both checks here.
    if env.enforcement_token.is_some() && env.executor() && RUN_READ_OPS.contains(&op) {
        return Ok(with(
            Via::Local {
                env: Box::new(env.clone()),
            },
            Vec::new(),
        ));
    }
    // 5: a role without its grant never uses the operator token.
    if env.role.as_deref() == Some("orchestrator") {
        return Err(CliError::new(
            Code::NotAllowed,
            roles::ORCHESTRATOR_NO_GRANT,
        ));
    }
    if env.executor() {
        return Err(CliError::new(Code::NotAllowed, roles::EXECUTOR_REFUSAL));
    }
    let local = |env: &CliEnv| {
        if needs_service(op) {
            return Err(service_only());
        }
        Ok(Via::Local {
            env: Box::new(env.clone()),
        })
    };
    // 6.
    if env.api_inprocess {
        return Ok(with(local(env)?, Vec::new()));
    }
    let explicit = matches!(env.port, crate::env::Port::Explicit(_));
    let base = base(env)?;
    // 7: token file, then the health probe.
    match token::read(&env.pacer_home.join("token"))? {
        token::Token::Usable { token, warning } => {
            if Http::probe_patient(&base, PROBE_TIMEOUT, PROBE_TRIES) {
                return Ok(with(
                    Via::Http(Http::new(base, token)),
                    warning.into_iter().collect(),
                ));
            }
        }
        token::Token::Absent => {}
    }
    // 8.
    if explicit {
        return Err(unavailable_service());
    }
    Ok(with(local(env)?, Vec::new()))
}

fn service_only() -> CliError {
    let mut error = CliError::new(
        Code::NotAllowed,
        "This operation requires a running service",
    )
    .hint("Start pacer serve; set PACER_PORT to select its connection");
    error.exit = Some(1);
    error
}

impl Client {
    pub fn kind(&self) -> Kind {
        match self.via {
            Via::Http(_) => Kind::Http,
            Via::Local { .. } => Kind::InProcess,
        }
    }

    fn timeout(&self, op: &str) -> Duration {
        let wanted = timeout_for(op);
        self.cap.map_or(wanted, |cap| cap.min(wanted))
    }

    pub fn hello(&self) -> Result<Hello, CliError> {
        match &self.via {
            Via::Http(http) => http.hello(self.cap.unwrap_or(DEFAULT_TIMEOUT)),
            Via::Local { .. } => Ok(local::hello()),
        }
    }

    pub fn human_call(&self, op: &str, params: Value) -> Result<Value, CliError> {
        match &self.via {
            Via::Http(http) => http.human_call(op, &params, self.timeout(op)),
            Via::Local { .. } => Err(service_only()),
        }
    }

    /// A read observation can cancel both its wait and the underlying HTTP socket.
    pub async fn call_cancellable(
        &self,
        op: &'static str,
        params: Value,
        cap: Duration,
    ) -> Result<Value, CliError> {
        match &self.via {
            Via::Http(http) => {
                http.call_cancellable(op, params, self.timeout(op).min(cap))
                    .await
            }
            Via::Local { env } => {
                if needs_service(op) {
                    return Err(service_only());
                }
                let env = env.clone();
                tokio::task::spawn_blocking(move || local::call(&env, op, params))
                    .await
                    .map_err(|_| CliError::new(Code::Internal, "Observation failed"))?
            }
        }
    }

    pub fn call_as_human(&self, op: &str, params: Value) -> Result<Value, CliError> {
        match &self.via {
            Via::Http(http) => http.call_as_human(op, &params, self.timeout(op)),
            Via::Local { env } => {
                if needs_service(op) {
                    return Err(service_only());
                }
                local::call_as(env, op, params, true)
            }
        }
    }

    pub fn call(&self, op: &str, params: Value) -> Result<Value, CliError> {
        match &self.via {
            Via::Http(http) => http.call(op, &params, self.timeout(op)),
            Via::Local { env } => {
                if needs_service(op) {
                    return Err(service_only());
                }
                local::call(env, op, params)
            }
        }
    }
}
