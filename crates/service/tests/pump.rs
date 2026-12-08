#![allow(clippy::unwrap_used)]
//! Rust-side goldens for the pump port. The Bun parity suite compares these
//! behaviors byte-for-byte with `pumpOnce`; these tests keep the Rust contract
//! checkable without a front-door binary.

use pacer_foundation::{Ctx, fsutil};
use pacer_service::{
    CoreEffects, StopFlag,
    pump::{Pump, entities, expiry, status_events},
};
use pacer_store::{TaskStore, outbox::read_outbox_since};
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};

struct NoEffects;
impl CoreEffects for NoEffects {
    fn call<'a>(
        &'a self,
        _request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, pacer_foundation::api::CoreError>> + Send + 'a>>
    {
        Box::pin(async { Ok(json!({})) })
    }
}

fn ctx(home: &std::path::Path) -> Ctx {
    let pacer_home = home.join(".pacer");
    std::fs::create_dir_all(pacer_home.join("state")).unwrap();
    std::fs::create_dir_all(pacer_home.join("link")).unwrap();
    Ctx::with(
        home.to_path_buf(),
        pacer_home,
        Default::default(),
        1_791_633_600.0,
    )
}

#[test]
fn task_data_carries_the_published_fields() {
    let task = json!({
        "id": "t-20260101-000000-aaaa",
        "state": "running",
        "question": {"at": 4},
        "executor": "codex",
        "createdAt": 1.0,
        "runnerPid": 42,
        "brief": {"goal": "do the work", "repo": "/repo"},
    });
    let data = entities::task_data(&task);
    assert_eq!(data["state"], "needs_input");
    assert_eq!(data["goal"], "do the work");
    assert_eq!(data["executor"], "codex");
    assert_eq!(data["updatedAt"], 4.0);
    assert_eq!(data["acceptanceState"], "none");
    assert_eq!(data["session"]["host"], "none");
}

#[test]
fn entity_diff_emits_removals_before_upserts() {
    let prev = BTreeMap::from([("task:old".to_owned(), "1".to_owned())]);
    let rows = vec![
        ("task".to_owned(), "new".to_owned(), json!({"id": "new"})),
        ("counts".to_owned(), "counts".to_owned(), json!({"open": 1})),
    ];
    let (events, next) = entities::entity_diff(&prev, &rows);
    assert_eq!(events[0]["data"]["id"], "old");
    assert_eq!(events[0]["data"]["removed"], true);
    assert_eq!(events.len(), 3);
    assert!(next.contains_key("counts:counts"));
}

#[test]
fn budget_key_ignores_generated_at() {
    let status = json!({"generatedAt":1,"strategy":"s","planner":"p","mode":"normal","providers":[],"executors":{"ranked":[]}});
    let a = status_events::budget_from_status(&status);
    let mut later = status.clone();
    later["generatedAt"] = json!(2);
    let b = status_events::budget_from_status(&later);
    assert_eq!(status_events::budget_key(&a), status_events::budget_key(&b));
    later["mode"] = json!("strict");
    assert_ne!(a, status_events::budget_from_status(&later));
}

#[test]
fn an_expired_pause_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    std::fs::write(
        ctx.pacer_home.join("state/pause.json"),
        r#"{"until":1,"reason":null,"by":null}"#,
    )
    .unwrap();
    assert!(expiry::expired_pause(&ctx).is_some());
    std::fs::write(
        ctx.pacer_home.join("state/pause.json"),
        r#"{"until":9999999999,"reason":null,"by":null}"#,
    )
    .unwrap();
    assert!(expiry::expired_pause(&ctx).is_none());
}

#[tokio::test]
async fn a_first_tick_publishes_a_task_entity() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    fsutil::write_json_atomic(
        &ctx.pacer_home.join("strategy.yaml"),
        &json!({"planner":"claude-code","providers":{"claude-code":{}}}),
    )
    .unwrap();
    let task = json!({
        "id": "t-20260101-000000-aaaa",
        "rev": 1,
        "state": "queued",
        "kind": "task",
        "attempts": [],
        "timeoutS": 60,
        "createdAt": ctx.now,
        "brief": {"goal": "port the pump", "repo": "/repo"},
        "queue": {"reason":"no_slot","since":ctx.now,"position":1},
    });
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&task, ctx.now).unwrap();
    drop(store);
    let pump = Pump::new(Arc::new(NoEffects));
    pump.tick(&ctx, &StopFlag::default()).await.unwrap();
    let rows = read_outbox_since(&ctx, 0.0).unwrap();
    assert!(rows.iter().any(|row| row["envelope"]["type"] == "task"
        && row["envelope"]["data"]["id"] == "t-20260101-000000-aaaa"));
    let seen: BTreeMap<String, String> =
        fsutil::read_json(&ctx.pacer_home.join("link/task-states.json")).unwrap_or_default();
    assert!(matches!(
        seen.get("t-20260101-000000-aaaa").map(String::as_str),
        Some("queued" | "running")
    ));
}
