#![allow(clippy::unwrap_used)]
//! Native supervision decisions that cannot be expressed as a TS parity home
//! alone: recorded stops must be delegated to Core, never failed natively.

use pacer_foundation::Ctx;
use pacer_service::{Supervise, supervise::RecordingEffects, tick_once};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::sync::Arc;

fn fixture_ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let pacer_home = home.join(".pacer");
    std::fs::create_dir_all(&pacer_home).unwrap();
    let now = 1_800_000_000.0;
    (dir, Ctx::with(home, pacer_home, Default::default(), now))
}

#[tokio::test]
async fn recorded_stop_without_a_run_is_delegated_not_failed() {
    let (_dir, ctx) = fixture_ctx();
    let id = "t-20260101-000000-aaaa";
    let task = json!({
        "id": id, "rev": 1, "createdAt": ctx.now - 100.0, "state": "running",
        "brief": {"repo": "/repo", "goal": "g"},
        "executor": "pacer-exec-direct", "executorProvider": "pacer-exec-direct",
        "attempts": [{"executor":"pacer-exec-direct","model":null,"startedAt":ctx.now-90.0,"endedAt":ctx.now-80.0,"exitCode":0,"timedOut":false,"limitHit":false,"log":"runner.log"}],
        "stopPending": {"reason":"user","requestedAt":ctx.now,"attempt":1},
        "runnerPid": 999_999,
    });
    {
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        store.insert(&task, ctx.now).unwrap();
    }
    let effects = Arc::new(RecordingEffects::new());
    tick_once(&Supervise::new(effects.clone(), vec![]), &ctx)
        .await
        .unwrap();
    let calls = effects.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .any(|call: &Value| { call["kind"] == "supervise.stop-reconcile" && call["id"] == id }),
        "recorded stop was not delegated: {calls:?}"
    );
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let after = store.read(id).unwrap().unwrap();
    assert_eq!(
        after["state"], "running",
        "Rust must not settle a recorded stop natively"
    );
}
