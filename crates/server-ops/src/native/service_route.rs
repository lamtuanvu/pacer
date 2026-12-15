#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
//! How a door with no core of its own reaches the operations that carry a rule (S1.15.9a, API-5).
//!
//! `pacer mcp` answers natively in its own process, where no plugin owner runs and no core is
//! asked. The operations the service gates, admission, review, `task.send` and stops
//! ([`pacer_task_ops::core_on::is_gated`]), therefore go to the running service with the owner
//! token, exactly as the CLI's `connectClient` does: the service then applies its policy plugins
//! (core off) or its core-on forwards (X4, X5, X7, X10, X11, core on). With no service they stay
//! in this process, except that a request a policy plugin could veto is refused: nothing here can
//! ask the plugin, and an open policy must not read as no policy.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::Value;
use std::time::Duration;

const DEFAULT_PORT: u16 = 4317;
const PROBE: Duration = Duration::from_millis(1500);
const CALL: Duration = Duration::from_secs(60);

fn unavailable(what: &str) -> CoreError {
    CoreError::new(
        Code::Unavailable,
        format!("{what} is unavailable in this build"),
    )
}

fn port(ctx: &Ctx) -> Result<u16, CoreError> {
    // A numeric loopback port only; no caller-controlled host or URL.
    ctx.env
        .get("PACER_PORT")
        .map_or(Ok(DEFAULT_PORT), |p| p.parse::<u16>())
        .map_err(|_| CoreError::new(Code::InvalidInput, "invalid PACER_PORT"))
}

fn unsafe_token() -> CoreError {
    CoreError::new(
        Code::NotAllowed,
        "The service token file is unsafe or unreadable",
    )
    .hint("It must be a regular file owned by you, mode 0600; run pacer serve to repair it.")
}

/// The owner token: `None` when there is no token file, an error when there is one that is not
/// safe or cannot be read (the CLI refuses it too, rather than read it as "no service"). It is
/// read, never created or repaired.
pub fn service_token(ctx: &Ctx) -> Result<Option<String>, CoreError> {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(ctx.pacer_home.join("token"))
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unsafe_token()),
    };
    let meta = file
        .metadata()
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    if !meta.is_file()
        || meta.mode() & 0o077 != 0
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.len() > 4096
    {
        return Err(unsafe_token());
    }
    let mut token = String::new();
    file.read_to_string(&mut token)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    Ok(Some(token.trim().to_owned()))
}

/// One operation over the service's HTTP door with `token` as the bearer; `extra` are more
/// request headers.
pub async fn service_call(
    ctx: &Ctx,
    token: &str,
    op: &str,
    params: Value,
    extra: &[(&str, &str)],
) -> Result<Value, CoreError> {
    pacer_core_bridge::service_sync::call(port(ctx)?, token, op, params, extra).await
}

fn message_to_task(op: &str, params: &Value) -> bool {
    op == "msg.send"
        && params["to"]
            .as_str()
            .is_some_and(|to| pacer_store::messages::task_of(to).is_some())
}

/// A policy plugin may veto `op`: admission, review, `task.send`, and a message to a task (it
/// starts a turn, which asks the "delegate" policy).
fn consults(op: &str, params: &Value) -> bool {
    pacer_task_ops::core_on::consults_policy(op) || message_to_task(op, params)
}

/// The refusal for a request a policy plugin could veto when nothing in this process can ask it.
/// The same text for the MCP door and the in-process CLI.
pub fn refuse_unasked(ctx: &Ctx, op: &str, params: &Value) -> Option<CoreError> {
    (consults(op, params) && pacer_task_ops::core_on::policy_plugins(ctx)).then(|| {
        CoreError::new(
            Code::Unavailable,
            "A policy plugin is enabled and no service answers: this process does not run policy plugins itself, so the request is refused rather than admitted unasked.",
        )
        .hint("Start pacer serve (the service asks the plugin), or disable the policy plugin.")
    })
}

/// A stable idempotency key for a delegate that names none, so asking again after a timeout finds
/// the task the service admitted.
fn keyed(op: &str, params: &Value) -> Value {
    use sha2::{Digest, Sha256};
    let mut params = params.clone();
    if op == "task.delegate"
        && params.get("request_id").is_none()
        && params.get("requestId").is_none()
        && let Some(map) = params.as_object_mut()
    {
        let digest = hex::encode(Sha256::digest(params_text(map).as_bytes()));
        map.insert("request_id".into(), format!("mcp-{}", &digest[..32]).into());
    }
    params
}

fn params_text(map: &serde_json::Map<String, Value>) -> String {
    Value::Object(map.clone()).to_string()
}

/// The service's answer to a gated `op`, or `None` when this process answers it. With a service
/// the request is the service's to apply. Without one, a request a policy plugin could veto is
/// refused rather than admitted unasked. `planner` is the participant a message speaks for (`None`
/// for an executor session, whose identity a service call cannot carry).
pub async fn through_service(
    ctx: &Ctx,
    op: &str,
    params: &Value,
    instance: &str,
    planner: Option<&str>,
) -> Option<Result<Value, CoreError>> {
    let msg = message_to_task(op, params) && planner.is_some();
    if !pacer_task_ops::core_on::is_gated(op) && !msg {
        return refuse_unasked(ctx, op, params).map(Err);
    }
    let inprocess = ctx.env.get("PACER_API").is_some_and(|v| v == "inprocess");
    if !inprocess && let Ok(port) = port(ctx) {
        let token = match service_token(ctx) {
            Ok(token) => token,
            Err(error) => return Some(Err(error)),
        };
        if let Some(token) = token
            && pacer_core_bridge::service_sync::up(port, PROBE).await
        {
            let session = planner.map(|p| p.strip_prefix("external:").unwrap_or(p));
            let mut extra = vec![("x-pacer-client-instance", instance)];
            if let (true, Some(session)) = (msg, session) {
                extra.push(("x-pacer-planner-session", session));
            }
            let call = service_call(ctx, &token, op, keyed(op, params), &extra);
            return Some(
                tokio::time::timeout(CALL, call)
                    .await
                    .unwrap_or_else(|_| Err(unavailable("service"))),
            );
        }
    }
    // A service the caller selected that does not answer is not a reason to answer alone.
    if !inprocess && ctx.env.get("PACER_PORT").is_some_and(|v| !v.is_empty()) {
        return Some(Err(CoreError::new(
            Code::NotAllowed,
            "The selected service is unavailable",
        )
        .hint(
            "Start pacer serve on the selected PACER_PORT; local fallback is disabled.",
        )));
    }
    refuse_unasked(ctx, op, params).map(Err)
}
