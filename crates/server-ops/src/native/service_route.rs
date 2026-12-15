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

/// The owner token, when a safe token file exists. It is read, never created or repaired.
pub fn service_token(ctx: &Ctx) -> Result<String, CoreError> {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(ctx.pacer_home.join("token"))
        .map_err(|_| unavailable("service"))?;
    let meta = file
        .metadata()
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    if !meta.is_file()
        || meta.mode() & 0o077 != 0
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.len() > 4096
    {
        return Err(unavailable("service"));
    }
    let mut token = String::new();
    file.read_to_string(&mut token)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    Ok(token.trim().to_owned())
}

/// One operation over the service's HTTP door with `token` as the bearer. `instance` names this
/// connection to the door, which uses it for the caller identity of `task.send`.
pub async fn service_call(
    ctx: &Ctx,
    token: &str,
    op: &str,
    params: Value,
    instance: Option<&str>,
) -> Result<Value, CoreError> {
    pacer_core_bridge::service_sync::call(port(ctx)?, token, op, params, instance).await
}

/// The service's answer to a gated `op`, or `None` when this process answers it. With a service
/// the request is the service's to apply. Without one, a request a policy plugin could veto is
/// refused rather than admitted unasked.
pub async fn through_service(
    ctx: &Ctx,
    op: &str,
    params: &Value,
    instance: &str,
) -> Option<Result<Value, CoreError>> {
    if !pacer_task_ops::core_on::is_gated(op) {
        return None;
    }
    let inprocess = ctx.env.get("PACER_API").is_some_and(|v| v == "inprocess");
    if !inprocess
        && let Ok(port) = port(ctx)
        && let Ok(token) = service_token(ctx)
        && pacer_core_bridge::service_sync::up(port, PROBE).await
    {
        let call = service_call(ctx, &token, op, params.clone(), Some(instance));
        return Some(
            tokio::time::timeout(CALL, call)
                .await
                .unwrap_or_else(|_| Err(unavailable("service"))),
        );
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
    (pacer_task_ops::core_on::consults_policy(op) && pacer_task_ops::core_on::policy_plugins(ctx))
        .then(|| {
            Err(CoreError::new(
                Code::Unavailable,
                "A policy plugin is enabled and no service answers: pacer mcp does not run policy plugins itself, so the request is refused rather than admitted unasked.",
            )
            .hint("Start pacer serve (the service asks the plugin), or disable the policy plugin."))
        })
}
