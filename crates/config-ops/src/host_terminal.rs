//! Native SSH argv/title composition for `host.terminal`.
//!
//! `pacer_lifecycle::hosts::terminal_ssh` owns the argv and title exactly as it does for Core.
//! Rust answers the schema and unknown-host refusals (`host_check_clean_setup_ops`) and composes
//! the opener request; the window opening itself is still an effect in Core through the
//! host-effects bridge (`host.terminal.effect`), because the terminal opener is owned by B5 and is
//! not in this crate yet. An app-session caller asks for the built-in terminal tab; an operator
//! bearer or CLI caller uses the external opener.
use pacer_config::strategy::load_strategy;
use pacer_foundation::{Ctx, api::{Code, CoreError}};
use pacer_lifecycle::hosts;
use serde_json::{Value, json};

/// The opener request Rust sends to Core for an admitted `host.terminal` call. `ssh` is the
/// configured host's target (`configured` in `src/remote/hosts.ts`); `app` is the per-request
/// cookie-auth flag that selects the built-in terminal (the B8-0 rule, now applied natively).
pub fn open_request(alias: &str, host: &Value, app: bool) -> Result<Value, CoreError> {
    let ssh = host
        .get("ssh")
        .and_then(Value::as_str)
        .filter(|ssh| !ssh.is_empty())
        .ok_or_else(|| CoreError::new(Code::InvalidInput, format!("host {alias} has no ssh target")))?;
    let mut request = hosts::terminal_ssh(alias, ssh, app);
    if app {
        // `appTerminal` in src/api/ops.ts forces `target: builtin` for cookie callers.
        request
            .as_object_mut()
            .expect("terminal_ssh always returns an object")
            .insert("target".into(), Value::from("builtin"));
    }
    Ok(request)
}

/// The sealed host-effects request for an admitted terminal call. `app` is the per-request
/// cookie-auth flag from the front door; the refusals themselves are `admit`'s job.
pub fn effect_request(ctx: &Ctx, params: &Value, app: bool) -> Result<Value, CoreError> {
    let alias = params.get("alias").and_then(Value::as_str).unwrap_or_default();
    let strategy = load_strategy(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Unavailable, error.to_string()))?;
    let host = strategy["hosts"].get(alias).ok_or_else(|| {
        CoreError::new(Code::InvalidInput, format!("unknown host {alias}"))
    })?;
    Ok(json!({"kind": "host.terminal.effect", "params": open_request(alias, host, app)?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn host() -> Value {
        json!({"ssh": "dev.example.invalid"})
    }

    #[test]
    fn operator_request_uses_the_external_ssh_argv() {
        let request = open_request("dev", &host(), false).unwrap();
        assert_eq!(request["argv"], json!(["ssh", "dev.example.invalid"]));
        assert_eq!(request["title"], json!("SSH dev"));
        assert!(request.get("target").is_none());
    }

    #[test]
    fn app_request_uses_builtin_argv_and_target() {
        let request = open_request("dev", &host(), true).unwrap();
        assert_eq!(
            request["argv"],
            json!(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "--", "dev.example.invalid"])
        );
        assert_eq!(request["title"], json!("SSH dev"));
        assert_eq!(request["target"], json!("builtin"));
    }

    #[test]
    fn a_host_without_an_ssh_target_is_refused() {
        let error = open_request("dev", &json!({}), false).unwrap_err();
        assert_eq!(error.code, Code::InvalidInput);
        assert_eq!(error.message, "host dev has no ssh target");
    }
}
