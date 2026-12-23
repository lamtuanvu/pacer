//! The delegation-family inputs that stay with the TypeScript core while it is on (S1.15 step
//! 7 fix round 1). With the core on Rust must never do less than the core did, so a case the
//! native service cannot match yet forwards, and is listed as an exception in the ledger and in
//! `docs/testing/s1-divergences.md`:
//!
//! - S1-X4: policy plugins. The core asks every enabled policy plugin, and a closed policy
//!   refuses without one; the native service has no plugin owner with the core on. This covers
//!   admission, `task.answer`, `dispatch.answer`, review and `task.send` continuation turns.
//! - S1-X5: `task.stop` of a task, and `dispatch.stop` of a subtree, that is not queued. Only
//!   the core's supervisor carries out a recorded stop of a running node.
//! - S1-X7: a runner on a remote host, an executor plugin or an Orca account. Admission, and
//!   the `retry` and `send_back` review verdicts, exclude them.
//! - S1-X10: `task.delegate` with a `messaging` override. The native delegation now stores it
//!   (M3 A9); the core-on forward stays until the doors close (D1).
//! - S1-X11: `task.answer` of a task a workflow step or question owns. The native answer does
//!   not settle the linked workflow question with the core on.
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
    "task.answer",
    "dispatch.answer",
];

/// The operations that consult policy plugins at the review point.
const REVIEWING: &[&str] = &["task.review", "dispatch.review"];

/// Whether the strategy asks for a policy: a closed policy, an enabled grant that may be a
/// policy plugin, or a strategy that cannot be read (it may hold a closed policy).
pub fn policy_plugins(ctx: &Ctx) -> bool {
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
        .any(|(id, grant)| {
            pacer_lifecycle::policy::may_be_policy(id, grant) && !disabled.contains(&id.as_str())
        })
}

/// Whether a policy plugin or the closed policy may veto `op`: admission, review and `task.send`
/// continuation turns (the S1-X4 set).
pub fn consults_policy(op: &str) -> bool {
    ADMITTING.contains(&op) || REVIEWING.contains(&op) || op == "task.send"
}

/// Whether `op` is one the core carries a rule for while it runs (S1-X4, X5, X7, X10, X11): a door
/// with no core of its own sends these to the service, which applies them.
pub fn is_gated(op: &str) -> bool {
    consults_policy(op) || matches!(op, "task.stop" | "dispatch.stop")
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

/// Whether the task is owned by a workflow step or has a workflow question. A home without the
/// workflow schema has none.
fn workflow_owned(ctx: &Ctx, id: &str) -> bool {
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return true;
    };
    let Ok(db) = store.connection() else {
        return true;
    };
    [
        ("workflow_steps", "task_id"),
        ("workflow_questions", "asker_task_id"),
    ]
    .iter()
    .any(|(table, column)| {
        let present = db
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
                [table],
                |_| Ok(()),
            )
            .is_ok();
        present
            && db
                .query_row(
                    &format!("SELECT 1 FROM {table} WHERE {column}=? LIMIT 1"),
                    [id],
                    |_| Ok(()),
                )
                .is_ok()
    })
}

/// Whether a `dispatch.stop` must reach the core's supervisor: a live node of the subtree is
/// anything but queued, or the subtree cannot be read.
fn work_stop_needs_supervisor(ctx: &Ctx, params: &Value) -> bool {
    let Some(id) = params.get("id").and_then(Value::as_str) else {
        return false;
    };
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return true;
    };
    let ids: Option<Vec<String>> = store.connection().ok().and_then(|db| {
        let mut statement = db
            .prepare(
                "WITH RECURSIVE subtree(id) AS (SELECT task_id FROM work_nodes WHERE task_id=? UNION ALL SELECT child.task_id FROM work_nodes child JOIN subtree ON child.parent_id=subtree.id) SELECT id FROM subtree",
            )
            .ok()?;
        statement
            .query_map([id], |r| r.get::<_, String>(0))
            .ok()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .ok()
    });
    let Some(ids) = ids else {
        // No work tables: the native answer refuses an unknown work.
        return false;
    };
    ids.iter().any(|node| match store.read(node) {
        Ok(Some(task)) => {
            task["archived"] != true
                && !matches!(
                    task["state"].as_str(),
                    Some("queued" | "done" | "partial" | "failed" | "limit" | "stopped")
                )
                && !(task["state"] == "needs_input"
                    && !pacer_js_json::js_semantics::truthy(&task["live"]))
        }
        Ok(None) => false,
        Err(_) => true,
    })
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
        // S1-X10: the native delegation stores the override too (A9); the core-on forward stays until D1.
        if op == "task.delegate" && params.get("messaging").is_some() {
            return true;
        }
        // S1-X11: a workflow step's answer settles the linked question in the core.
        if op == "task.answer"
            && params
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| workflow_owned(ctx, id))
        {
            return true;
        }
        return policy_plugins(ctx) || excluded_runner(ctx, params);
    }
    if REVIEWING.contains(&op) {
        // A retry or a send back may start the work again on a runner admission excludes.
        let restarts = op == "task.review"
            && matches!(
                params.get("verdict").and_then(Value::as_str),
                Some("retry" | "send_back")
            );
        return policy_plugins(ctx) || (restarts && excluded_runner(ctx, params));
    }
    match op {
        "task.send" => policy_plugins(ctx),
        "task.stop" => stop_needs_supervisor(ctx, params),
        "dispatch.stop" => work_stop_needs_supervisor(ctx, params),
        _ => false,
    }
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

    /// A grant stored for a bundled plugin's id is no policy plugin; one for an installed plugin may be.
    #[test]
    fn a_bundled_grant_is_no_policy_plugin() {
        let grant = |id: &str, policy: &str| {
            format!("    {id}: {{version: 1.0.0, capabilities: [log]{policy}}}\n")
        };
        let bundled = grant("pacer-notify", "") + &grant("pacer-endpoints", ", policy: true");
        let head = format!("{BASE}plugins:\n  installed:\n{bundled}");
        assert!(!policy_plugins(&ctx(&head).1));
        for policy in ["", ", policy: true"] {
            let (_dir, ctx) = ctx(&(head.clone() + &grant("fx-policy", policy)));
            assert!(policy_plugins(&ctx), "{policy}");
        }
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

    #[test]
    fn a_policy_plugin_keeps_task_send_and_the_answers_with_the_core() {
        let (_dir, plain) = ctx(BASE);
        let (_dir2, policy) = ctx(&format!("{BASE}plugins: {{policy: {{mode: closed}}}}\n"));
        for op in ["task.send", "task.answer", "dispatch.answer"] {
            assert!(!stays_forwarded(&plain, op, &json!({"id": "t"})), "{op}");
            assert!(stays_forwarded(&policy, op, &json!({"id": "t"})), "{op}");
        }
    }

    #[test]
    fn a_review_that_starts_work_again_keeps_an_excluded_runner_with_the_core() {
        let strategy = "planner: claude-code\naccounts: {claude: {kind: claude}, codex: {kind: codex}}\nrunners: {claude-code: {}, 'codex@box': {}}\nhosts: {box: {ssh: example-host}}\n";
        let (_dir, ctx) = ctx(strategy);
        for verdict in ["retry", "send_back"] {
            let params = json!({"id": "t", "verdict": verdict, "executor": "codex@box"});
            assert!(stays_forwarded(&ctx, "task.review", &params), "{verdict}");
        }
        let accept = json!({"id": "t", "verdict": "accept", "executor": "codex@box"});
        assert!(!stays_forwarded(&ctx, "task.review", &accept));
        assert!(!stays_forwarded(&ctx, "dispatch.review", &accept));
    }

    #[test]
    fn a_subtree_with_a_running_node_keeps_dispatch_stop_with_the_core() {
        let (_dir, ctx) = ctx(BASE);
        let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
        let store = &mut state.tasks;
        for (id, parent, state) in [
            ("t-20261119-000000-aaaa", None, "queued"),
            (
                "t-20261119-000000-bbbb",
                Some("t-20261119-000000-aaaa"),
                "running",
            ),
            ("t-20261119-000000-cccc", None, "queued"),
        ] {
            let task = json!({"id": id, "rev": 1, "brief": {"goal": "g", "repo": "/r"}, "state": state,
                "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null});
            store.insert(&task, 1.0).unwrap();
            store
                .connection()
                .unwrap()
                .execute(
                    "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?,?,?,0,'{}','[]')",
                    rusqlite::params![id, parent, parent.unwrap_or(id)],
                )
                .unwrap();
        }
        drop(state);
        let stop = |id: &str| stays_forwarded(&ctx, "dispatch.stop", &json!({"id": id}));
        assert!(stop("t-20261119-000000-aaaa"));
        assert!(!stop("t-20261119-000000-cccc"));
        assert!(!stop("t-20261119-000000-zzzz"));
    }

    #[test]
    fn the_gated_set_is_what_the_core_on_rules_name() {
        for op in ADMITTING.iter().chain(REVIEWING) {
            assert!(consults_policy(op) && is_gated(op), "{op}");
        }
        assert!(consults_policy("task.send") && is_gated("task.send"));
        for op in ["task.stop", "dispatch.stop"] {
            assert!(is_gated(op) && !consults_policy(op), "{op}");
        }
        for op in ["task.get", "task.wait", "msg.send", "task.request_review"] {
            assert!(!is_gated(op), "{op}");
        }
    }
}
