//! Native `runner.check` (`checkRunner` in `src/core/runner-check.ts`).
//!
//! The public schema is `z.object({id})`: unknown keys such as `test` are
//! stripped, so every accepted input starts the check job. Rust answers what
//! TypeScript refuses before `startJob` (the enforcement identity, params and
//! unknown runners). A configured runner starts the check job in the service
//! that owns the job files: the Rust service when the core is off ([`check_target`]
//! gives it the resolved runner id; the five steps are `pacer-runner-check`), the
//! TypeScript service otherwise, so a running core keeps it forwarded. An
//! unloadable strategy and prototype-key ids forward too while it runs, so TypeScript
//! reports them in its own words; core off they are refused here (SW2-2).
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
use crate::limits_refresh_ops::PROTOTYPE_KEYS;
use crate::runner_ops::{authorize, invalid, params_object, type_name};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::resolve_runner;
use serde_json::Value;

enum Plan {
    Refuse(CoreError),
    Forward,
}

/// Inputs that start the check job (while the core runs), or that only TypeScript reports.
pub fn runner_check_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    // Core off, the service starts the check job itself and words every refusal (`check_target`).
    op == "runner.check"
        && !pacer_foundation::core_off::is_off()
        && matches!(plan(ctx, params), Plan::Forward)
}

/// The runner id a `runner.check` job targets (TypeScript's `runner.id`, aliases resolved),
/// after the refusals that come before any job.
///
/// # Errors
/// `invalid_input`, `not_allowed` or `unknown_executor` as TypeScript reports them; any other
/// input (an unreadable strategy, a prototype key) answers `unavailable`.
pub fn check_target(ctx: &Ctx, params: &Value) -> Result<String, CoreError> {
    let id = check_id(ctx, params)?;
    let core_off = pacer_foundation::core_off::is_off();
    let forwarded = || {
        CoreError::new(
            Code::Unavailable,
            "runner.check cannot read this strategy natively",
        )
        .hint("Retry runner.check.")
    };
    // An inherited object key is no runner: core off it is refused as unknown (SW2-2).
    if PROTOTYPE_KEYS.contains(&id.as_str()) {
        return Err(if core_off {
            CoreError::new(Code::UnknownExecutor, format!("unknown runner {id}"))
        } else {
            forwarded()
        });
    }
    // An unreadable strategy is refused in the loader's words (SW2-2).
    let strategy = load_strategy(&ctx.pacer_home).map_err(|error| {
        if core_off {
            invalid(error.to_string()).hint("Check the strategy file, then retry runner.check.")
        } else {
            forwarded()
        }
    })?;
    resolve_runner(&strategy, &id)
        .and_then(|runner| runner["id"].as_str().map(str::to_owned))
        .ok_or_else(|| CoreError::new(Code::UnknownExecutor, format!("unknown runner {id}")))
}

/// Only the refusals: starting the job is the service's (`pacer-server`).
pub fn runner_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        match plan(ctx, &params) {
            Plan::Refuse(error) => Err(error),
            Plan::Forward => Err(CoreError::new(
                Code::Unavailable,
                "runner.check starts its check job in the service",
            )
            .hint("Retry runner.check.")),
        }
    })
}

fn plan(ctx: &Ctx, params: &Value) -> Plan {
    match check_id(ctx, params) {
        Err(error) => Plan::Refuse(error),
        Ok(id) if PROTOTYPE_KEYS.contains(&id.as_str()) => Plan::Forward,
        Ok(id) => match load_strategy(&ctx.pacer_home) {
            Err(_) => Plan::Forward,
            Ok(strategy) if resolve_runner(&strategy, &id).is_some() => Plan::Forward,
            Ok(_) => Plan::Refuse(CoreError::new(
                Code::UnknownExecutor,
                format!("unknown runner {id}"),
            )),
        },
    }
}

/// The caller policy, then `z.object({id: z.string().min(1).max(128)})`.
/// Zod measures string length in code points, not UTF-16 units.
fn check_id(ctx: &Ctx, params: &Value) -> Result<String, CoreError> {
    authorize(ctx)?;
    match params_object(params)?.get("id") {
        Some(Value::String(id)) => match id.chars().count() {
            0 => Err(invalid(
                "id: Too small: expected string to have >=1 characters",
            )),
            n if n > 128 => Err(invalid(
                "id: Too big: expected string to have <=128 characters",
            )),
            _ => Ok(id.clone()),
        },
        other => Err(invalid(format!(
            "id: Invalid input: expected string, received {}",
            other.map_or("undefined", type_name)
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n";

    fn ctx_with(dir: &std::path::Path, env: &[(&str, &str)]) -> Ctx {
        let env: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        Ctx::with(dir.into(), dir.into(), env, 1.0)
    }

    fn refusal(ctx: &Ctx, params: Value) -> CoreError {
        match plan(ctx, &params) {
            Plan::Refuse(error) => error,
            Plan::Forward => panic!("{params} forwarded"),
        }
    }

    #[test]
    fn validates_id_like_the_public_schema() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_with(dir.path(), &[]);
        assert_eq!(
            refusal(&ctx, json!({})).message,
            "id: Invalid input: expected string, received undefined"
        );
        assert_eq!(
            refusal(&ctx, json!({"id": 1})).message,
            "id: Invalid input: expected string, received number"
        );
        assert_eq!(
            refusal(&ctx, json!({"id": ""})).message,
            "id: Too small: expected string to have >=1 characters"
        );
        assert_eq!(
            refusal(&ctx, json!({"id": "😀".repeat(129)})).message,
            "id: Too big: expected string to have <=128 characters"
        );
        assert_eq!(
            check_id(&ctx, &json!({"id": "😀".repeat(128)})).unwrap(),
            "😀".repeat(128)
        );
        assert_eq!(
            refusal(&ctx, json!([])).message,
            "params: Invalid input: expected object, received array"
        );
        let token = ctx_with(dir.path(), &[("PACER_ENFORCEMENT_TOKEN", "t")]);
        assert_eq!(
            refusal(&token, json!({"id": "codex"})).code,
            Code::NotAllowed
        );
    }

    #[test]
    fn the_target_is_the_resolved_runner_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
        let ctx = ctx_with(dir.path(), &[]);
        assert_eq!(
            check_target(&ctx, &json!({"id": "codex"})).unwrap(),
            "codex"
        );
        assert_eq!(
            check_target(&ctx, &json!({"id": "codex#codex"})).unwrap(),
            "codex"
        );
        let error = check_target(&ctx, &json!({"id": "cursor"})).unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::UnknownExecutor, "unknown runner cursor")
        );
        assert_eq!(
            check_target(&ctx, &json!({"id": "constructor"}))
                .unwrap_err()
                .code,
            Code::Unavailable
        );
        assert_eq!(
            check_target(&ctx, &json!({})).unwrap_err().code,
            Code::InvalidInput
        );
    }

    #[test]
    fn refuses_unknown_runners_and_forwards_the_check_job() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
        let ctx = ctx_with(dir.path(), &[]);
        let unknown = refusal(&ctx, json!({"id": "cursor", "test": false}));
        assert_eq!(unknown.code, Code::UnknownExecutor);
        assert_eq!(unknown.message, "unknown runner cursor");
        assert!(unknown.hint.is_none());
        for params in [
            json!({"id": "codex"}),
            json!({"id": "codex", "test": false}),
            json!({"id": "codex#codex@local"}),
            json!({"id": "constructor"}),
        ] {
            assert!(runner_check_stays_forwarded(&ctx, "runner.check", &params));
        }
        assert!(!runner_check_stays_forwarded(
            &ctx,
            "runner.add",
            &json!({"id": "codex"})
        ));
        std::fs::write(dir.path().join("strategy.yaml"), "planner: [\n").unwrap();
        assert!(runner_check_stays_forwarded(
            &ctx,
            "runner.check",
            &json!({"id": "nope"})
        ));
    }
}
