#![allow(clippy::unwrap_used)]
//! Rust-side drain goldens: native admission and the `drain.core` effect seam.

use pacer_foundation::{Ctx, api::CoreError};
use pacer_service::{
    CoreEffects, LoopError,
    drain::{self, RunnerSpawn},
};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct Recorder {
    spawned: Arc<Mutex<Vec<String>>>,
}
impl RunnerSpawn for Recorder {
    fn spawn(&self, _ctx: &Ctx, task_id: &str, _lease: &str) -> Result<Option<u32>, LoopError> {
        self.spawned.lock().unwrap().push(task_id.to_owned());
        Ok(Some(4242))
    }
}

struct Effects {
    calls: Arc<Mutex<Vec<Value>>>,
}
impl CoreEffects for Effects {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        let calls = self.calls.clone();
        Box::pin(async move {
            calls.lock().unwrap().push(request);
            Ok(json!({"spawned":["t-20260101-000000-bbbb"]}))
        })
    }
}

fn fixture(dir: &std::path::Path, strategy: Value) -> Ctx {
    let pacer_home = dir.join(".pacer");
    std::fs::create_dir_all(pacer_home.join("state")).unwrap();
    // The text `pacer strategy save` writes: block YAML, never JSON.
    std::fs::write(
        pacer_home.join("strategy.yaml"),
        pacer_config::doc::stringify_bun(&strategy),
    )
    .unwrap();
    let ctx = Ctx::with(
        dir.to_path_buf(),
        pacer_home.clone(),
        Default::default(),
        1_791_633_600.0,
    );
    let mut store = TaskStore::open(&pacer_home).unwrap();
    for (index, id) in ["t-20260101-000000-aaaa", "t-20260101-000000-bbbb"]
        .iter()
        .enumerate()
    {
        store
            .insert(
                &json!({
                    "id": id,
                    "rev": 1,
                    "state": "queued",
                    "kind": "task",
                    "attempts": [],
                    "timeoutS": 60,
                    "requestedExecutor": "codex",
                    "createdAt": ctx.now - 10.0 + index as f64,
                    "brief": {"goal": format!("task {index}"), "repo": "/repo"},
                    "queue": {"reason":"no_slot","since":ctx.now,"position":index + 1},
                }),
                ctx.now,
            )
            .unwrap();
    }
    ctx
}

fn strategy() -> Value {
    json!({
        "planner":"claude-code",
        "accounts":{"claude-code":{"kind":"claude"},"codex":{"kind":"codex"}},
        "runners":{"codex":{"max_tasks":1}},
        "routing":[{"default":["codex"]}],
        "pacing":{"policy":"priority","order":["codex"]}
    })
}

#[tokio::test]
async fn native_drain_launches_one_task_when_a_slot_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fixture(dir.path(), strategy());
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let effects = Effects {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let outcome = drain::drain_queue(
        &ctx,
        &effects,
        &Recorder {
            spawned: spawned.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome.spawned, vec!["t-20260101-000000-aaaa"]);
    assert_eq!(
        spawned.lock().unwrap().as_slice(),
        &["t-20260101-000000-aaaa"]
    );
    assert!(effects.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_machine_guard_keeps_every_task_queued() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = strategy();
    s["execution"] = json!({"machine_guard": {"reason":"machine_memory_pressure","detail":"memory pressure critical","machine":{}}});
    let ctx = fixture(dir.path(), s);
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let effects = Effects {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let outcome = drain::drain_queue(
        &ctx,
        &effects,
        &Recorder {
            spawned: spawned.clone(),
        },
    )
    .await
    .unwrap();
    assert!(outcome.spawned.is_empty());
    assert!(spawned.lock().unwrap().is_empty());
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let task = store.read("t-20260101-000000-aaaa").unwrap().unwrap();
    assert_eq!(task["queue"]["reason"], "machine_memory_pressure");
}

#[tokio::test]
async fn an_installed_policy_plugin_routes_drain_through_core() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = strategy();
    s["plugins"] =
        json!({"installed":{"policy-fixture":{"version":"1.0.0","capabilities":["policy"]}}});
    let ctx = fixture(dir.path(), s);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let effects = Effects {
        calls: calls.clone(),
    };
    let outcome = drain::drain_queue(
        &ctx,
        &effects,
        &Recorder {
            spawned: Arc::new(Mutex::new(Vec::new())),
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome.spawned, vec!["t-20260101-000000-bbbb"]);
    assert_eq!(calls.lock().unwrap()[0]["kind"], "drain.core");
}

fn states(ctx: &Ctx) -> Vec<String> {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    ["t-20260101-000000-aaaa", "t-20260101-000000-bbbb"]
        .iter()
        .map(|id| {
            store.read(id).unwrap().unwrap()["state"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[allow(clippy::result_large_err)] // LoopError carries CoreError, the shared operation ABI.
async fn drain_once(ctx: &Ctx) -> Result<Vec<String>, LoopError> {
    let effects = Effects {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    drain::drain_queue(
        ctx,
        &effects,
        &Recorder {
            spawned: Arc::new(Mutex::new(Vec::new())),
        },
    )
    .await
    .map(|outcome| outcome.spawned)
}

/// The review's case: a block-YAML strategy naming the executor, and queued tasks
/// that request it. A strategy read as `{}` failed them as "removed".
#[tokio::test]
async fn a_yaml_strategy_naming_the_requested_executor_never_fails_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fixture(dir.path(), strategy());
    let text = std::fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap();
    assert!(
        !text.trim_start().starts_with('{'),
        "fixture must be block YAML: {text}"
    );
    let spawned = drain_once(&ctx).await.unwrap();
    assert_eq!(spawned, vec!["t-20260101-000000-aaaa"]);
    assert_eq!(states(&ctx), vec!["running", "queued"]);
}

#[tokio::test]
async fn a_paused_delegation_neither_fails_nor_starts_queued_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fixture(dir.path(), strategy());
    std::fs::write(
        ctx.pacer_home.join("state/pause.json"),
        json!({"until": ctx.now + 3600.0, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
    assert!(drain_once(&ctx).await.unwrap().is_empty());
    assert_eq!(states(&ctx), vec!["queued", "queued"]);
}

/// `drainQueue` checks the pause before the removed-runner check, so a paused
/// task whose runner is gone waits; once resumed it fails.
#[tokio::test]
async fn a_removed_requested_executor_fails_only_when_not_paused() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = strategy();
    s["accounts"] = json!({"claude-code": {"kind": "claude"}});
    s["runners"] = json!({"claude-code": {"max_tasks": 1}});
    s["routing"] = json!([{"default": ["claude-code"]}]);
    s["pacing"] = json!({"policy":"priority","order":["claude-code"]});
    let ctx = fixture(dir.path(), s);
    let pause = ctx.pacer_home.join("state/pause.json");
    std::fs::write(
        &pause,
        json!({"until": ctx.now + 3600.0, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
    drain_once(&ctx).await.unwrap();
    assert_eq!(states(&ctx), vec!["queued", "queued"]);
    std::fs::remove_file(&pause).unwrap();
    drain_once(&ctx).await.unwrap();
    assert_eq!(states(&ctx), vec!["failed", "failed"]);
}

/// `loadStrategy` throws in `drainQueue`: the tick fails and the queue is untouched.
#[tokio::test]
async fn an_invalid_strategy_fails_the_tick_and_leaves_the_queue_alone() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fixture(dir.path(), strategy());
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: [unclosed\n").unwrap();
    assert!(drain_once(&ctx).await.is_err());
    assert_eq!(states(&ctx), vec!["queued", "queued"]);
}

/// Repository identity is resolved before the pause check (`resolvePolicyRepo`):
/// under a project policy that names executors an unverifiable repository fails
/// the task even while paused, with the reason the repository step reports.
#[tokio::test]
async fn an_unverifiable_repository_fails_under_a_strict_project_policy() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fixture(dir.path(), strategy());
    std::fs::write(
        ctx.pacer_home.join("state/project-strategies.json"),
        json!({"version":1,"projects":{"local:abcdef123456":{"rev":1,"executors":["codex#old@local"]}}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        ctx.pacer_home.join("state/pause.json"),
        json!({"until": ctx.now + 3600.0, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
    drain_once(&ctx).await.unwrap();
    assert_eq!(states(&ctx), vec!["failed", "failed"]);
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let task = store.read("t-20260101-000000-aaaa").unwrap().unwrap();
    assert_eq!(
        task["result"]["report"],
        "CoreError: Cannot establish repository identity for project routing"
    );
}
