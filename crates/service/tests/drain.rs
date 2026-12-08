#![allow(clippy::unwrap_used)]
//! Rust-side drain goldens: native admission and the `drain.core` effect seam.

use pacer_foundation::{Ctx, api::CoreError, fsutil};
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
    fsutil::write_json_atomic(&pacer_home.join("strategy.yaml"), &strategy).unwrap();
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
    s["machineGuard"] = json!({"reason":"machine_memory_pressure","detail":"memory pressure critical","machine":{}});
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
