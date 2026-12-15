//! The delegation-family inputs that stay with the TypeScript core while it is on (S1.15 step
//! 7 fix round 1). With the core on Rust must never do less than the core did, so a case the
//! native service cannot match yet forwards, and is listed as an exception in the ledger and in
//! `docs/testing/s1-divergences.md`:
//!
//! - S1-X4: policy plugins. The core asks every enabled policy plugin, and a closed policy
//!   refuses without one; the native service has no plugin owner with the core on.
//! - S1-X5: `task.stop` of a task that is not queued. Only the core's supervisor carries out a
//!   recorded stop of a running, launching or reserved task.
//! - S1-X7: a runner on a remote host, an executor plugin or an Orca account. Admission here
//!   excludes them.
//!
//! - S1-X10: `task.delegate` with a `messaging` override. The native delegation does not store it.
//!
//! Every predicate is false with the core off, where the native answers are the behaviour.
use pacer_config::strategy::{StrategyError, load_strategy};
use pacer_foundation::Ctx;
use pacer_store::TaskStore;
use serde_json::Value;

const BUILT_IN_AGENTS: &[&str] = &["claude-code", "codex", "cursor", "grok", "agy", "opencode"];

/// The operations that admit work and so consult policy plugins and the runner exclusions.
const ADMITTING: &[&str] = &[
    "task.delegate",
    "task.retry",
    "task.retry_all",
    "doctor.fix.delegate",
    "dispatch.submit",
    "dispatch.child",
    "dispatch.retry",
];

/// The operations that consult policy plugins at the review point.
const REVIEWING: &[&str] = &["task.review", "dispatch.review"];

/// Whether the strategy asks for a policy: a closed policy, an enabled grant that may be a
/// policy plugin, or a strategy that cannot be read (it may hold a closed policy).
fn policy_plugins(ctx: &Ctx) -> bool {
    let strategy = match load_strategy(&ctx.pacer_home) {
        Ok(strategy) => strategy,
        Err(StrategyError::Missing(_)) => return false,
        Err(_) => return true,
    };
    let plugins = &strategy["plugins"];
    if plugins["policy"]["mode"] == "closed" {
        return true;
    }
    let disabled: Vec<&str> = plugins["disabled"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    plugins["installed"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(id, grant)| grant["policy"] != false && !disabled.contains(&id.as_str()))
}

/// Whether the request may land on a runner admission excludes: the named executor is one, or
/// none is named and the strategy holds one that routing could pick.
fn excluded_runner(ctx: &Ctx, params: &Value) -> bool {
    let Ok(strategy) = load_strategy(&ctx.pacer_home) else {
        return false;
    };
    let excluded = |runner: &Value| {
        let account = runner["account"].as_str().unwrap_or("");
        runner["host"].as_str().is_some_and(|h| !h.is_empty())
            || !BUILT_IN_AGENTS.contains(&runner["agent"].as_str().unwrap_or(""))
            || strategy["accounts"][account]["source"] == "orca"
    };
    match params.get("executor").and_then(Value::as_str) {
        Some(named) => pacer_lifecycle::resolve_runner(&strategy, named).is_some_and(excluded),
        None => strategy["runners"]
            .as_object()
            .into_iter()
            .flatten()
            .any(|(_, runner)| excluded(runner)),
    }
}

/// Whether a stop must reach the core's supervisor: the task is anything but queued, or its
/// record cannot be read.
fn stop_needs_supervisor(ctx: &Ctx, params: &Value) -> bool {
    let Some(id) = params.get("id").and_then(Value::as_str) else {
        return false;
    };
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return true;
    };
    match store.read(id) {
        Ok(Some(task)) => task["state"] != "queued",
        Ok(None) => false,
        Err(_) => true,
    }
}

/// Whether `op` with `params` stays with the core, with the core on.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() {
        return false;
    }
    if ADMITTING.contains(&op) {
        // S1-X10: the native delegation takes no `messaging` override; the core stores it on the task.
        if op == "task.delegate" && params.get("messaging").is_some() {
            return true;
        }
        return policy_plugins(ctx) || excluded_runner(ctx, params);
    }
    if REVIEWING.contains(&op) {
        return policy_plugins(ctx);
    }
    op == "task.stop" && stop_needs_supervisor(ctx, params)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    const BASE: &str = "planner: claude-code\naccounts: {claude: {kind: claude}, codex: {kind: codex}}\nrunners: {claude-code: {}, codex: {}}\n";

    fn ctx(strategy: &str) -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".pacer");
        std::fs::create_dir_all(home.join("state")).unwrap();
        std::fs::write(home.join("strategy.yaml"), strategy).unwrap();
        load_strategy(&home).unwrap();
        let ctx = Ctx::with(dir.path().into(), home, HashMap::new(), 10.0);
        (dir, ctx)
    }

    #[test]
    fn a_plain_strategy_forwards_nothing() {
        let (_dir, ctx) = ctx(BASE);
        for op in ADMITTING.iter().chain(REVIEWING) {
            assert!(!stays_forwarded(&ctx, op, &json!({})), "{op}");
        }
    }

    #[test]
    fn a_closed_policy_or_an_enabled_grant_forwards_admission_and_review() {
        for extra in [
            "plugins: {policy: {mode: closed}}\n",
            "plugins: {installed: {fx-policy: {version: '1.0.0', hash: h, capabilities: [policy], policy: true}}}\n",
        ] {
            let (_dir, ctx) = ctx(&format!("{BASE}{extra}"));
            for op in ADMITTING.iter().chain(REVIEWING) {
                assert!(stays_forwarded(&ctx, op, &json!({})), "{op} {extra}");
            }
            assert!(!stays_forwarded(&ctx, "task.wait", &json!({})));
        }
        let (_dir, ctx) = ctx(&format!(
            "{BASE}plugins: {{installed: {{fx: {{version: '1.0.0', capabilities: [], policy: false}}}}}}\n"
        ));
        assert!(!stays_forwarded(&ctx, "task.delegate", &json!({})));
    }

    #[test]
    fn a_runner_admission_excludes_forwards_when_it_may_be_chosen() {
        let strategy = "planner: claude-code\naccounts: {claude: {kind: claude}, codex: {kind: codex}}\nrunners: {claude-code: {}, 'codex@box': {}}\nhosts: {box: {ssh: example-host}}\n";
        let (_dir, ctx) = ctx(strategy);
        // Routing may pick it.
        assert!(stays_forwarded(&ctx, "task.delegate", &json!({})));
        // Named explicitly.
        assert!(stays_forwarded(
            &ctx,
            "task.delegate",
            &json!({"executor": "codex@box"})
        ));
        // Another executor is named: native.
        assert!(!stays_forwarded(
            &ctx,
            "task.delegate",
            &json!({"executor": "claude-code"})
        ));
    }

    #[test]
    fn a_messaging_override_keeps_task_delegate_with_the_core() {
        let (_dir, ctx) = ctx(BASE);
        assert!(stays_forwarded(
            &ctx,
            "task.delegate",
            &json!({"messaging": {"rules": []}})
        ));
        assert!(!stays_forwarded(&ctx, "task.delegate", &json!({})));
        assert!(!stays_forwarded(
            &ctx,
            "task.retry",
            &json!({"messaging": {}})
        ));
    }

    #[test]
    fn only_a_queued_task_stops_natively() {
        let (_dir, ctx) = ctx(BASE);
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        for (id, state) in [
            ("t-20261119-000000-aaaa", "queued"),
            ("t-20261119-000000-bbbb", "running"),
        ] {
            let task = json!({"id": id, "rev": 1, "brief": {"goal": "g", "repo": "/r"}, "state": state,
                "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null});
            store.insert(&task, 1.0).unwrap();
        }
        drop(store);
        assert!(!stays_forwarded(
            &ctx,
            "task.stop",
            &json!({"id": "t-20261119-000000-aaaa"})
        ));
        assert!(stays_forwarded(
            &ctx,
            "task.stop",
            &json!({"id": "t-20261119-000000-bbbb"})
        ));
        assert!(!stays_forwarded(
            &ctx,
            "task.stop",
            &json!({"id": "t-20261119-000000-cccc"})
        ));
    }
}
