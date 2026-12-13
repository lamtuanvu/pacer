#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};

struct Probe {
    kind: &'static str,
    wait_ms: u64,
    fail: bool,
}

impl JobHandler for Probe {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        vec!["Work".into(), "After".into()]
    }
    fn cancellable(&self) -> bool {
        true
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            run.steps.start("Work", Some("working"));
            tokio::time::sleep(Duration::from_millis(self.wait_ms)).await;
            if self.fail {
                run.steps.fail("Work", "it broke");
                return Err(CoreError::new(Code::NotAllowed, "it broke"));
            }
            run.steps.pass("Work", None);
            Ok(())
        })
    }
}

fn setup(kinds: &[(&'static str, u64, bool)]) -> (tempfile::TempDir, Ctx, Arc<JobEngine>) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 1000.0);
    let engine = engine(&ctx);
    for (kind, wait_ms, fail) in kinds {
        engine.register(Arc::new(Probe {
            kind,
            wait_ms: *wait_ms,
            fail: *fail,
        }));
    }
    (dir, ctx, engine)
}

#[tokio::test]
async fn a_job_runs_to_passed_and_is_stored() {
    let (_d, ctx, engine) = setup(&[("test.ok", 5, false)]);
    let job = engine.start(&ctx, "test.ok", "t", json!({})).await.unwrap();
    assert_eq!(job["state"], "passed");
    assert_eq!(job["steps"][0]["state"], "passed");
    assert_eq!(job["steps"][1]["state"], "skipped");
    let stored = store::read(&ctx, job["id"].as_str().unwrap()).unwrap();
    assert_eq!(stored["state"], "passed");
    assert_eq!(stored["pid"], std::process::id());
    assert!(stored["endedAt"].is_number());
}

#[tokio::test]
async fn a_failing_handler_fails_the_job_with_its_error() {
    let (_d, ctx, engine) = setup(&[("test.bad", 1, true)]);
    let job = engine
        .start(&ctx, "test.bad", "t", json!({}))
        .await
        .unwrap();
    assert_eq!(job["state"], "failed");
    assert_eq!(job["error"]["code"], "not_allowed");
    assert_eq!(job["steps"][0]["state"], "failed");
}

#[tokio::test]
async fn a_second_start_for_the_same_target_returns_the_running_job() {
    let (_d, ctx, engine) = setup(&[("test.slow", 400, false)]);
    engine.set_daemon(true);
    let first = engine
        .start(&ctx, "test.slow", "t", json!({}))
        .await
        .unwrap();
    let second = engine
        .start(&ctx, "test.slow", "t", json!({}))
        .await
        .unwrap();
    assert_eq!(first["id"], second["id"]);
    assert_eq!(first["state"], "running");
    let other = engine
        .start(&ctx, "test.slow", "u", json!({}))
        .await
        .unwrap();
    assert_ne!(first["id"], other["id"]);
}

#[tokio::test]
async fn concurrent_starts_make_one_job_per_target() {
    let (_d, ctx, engine) = setup(&[("test.slow", 150, false)]);
    engine.set_daemon(true);
    let mut calls = Vec::new();
    for i in 0..12 {
        let (engine, ctx) = (engine.clone(), ctx.clone());
        calls.push(tokio::spawn(async move {
            engine
                .start(&ctx, "test.slow", &format!("t{}", i % 3), json!({}))
                .await
                .unwrap()
        }));
    }
    let mut ids = std::collections::BTreeSet::new();
    for call in calls {
        ids.insert(call.await.unwrap()["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(ids.len(), 3);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(store::list(&ctx).iter().all(|j| j["state"] == "passed"));
}

#[tokio::test]
async fn a_file_cancel_from_another_process_stops_the_job() {
    let (_d, ctx, engine) = setup(&[("test.slow", 5000, false)]);
    engine.set_daemon(true);
    let job = engine
        .start(&ctx, "test.slow", "t", json!({}))
        .await
        .unwrap();
    let mut cancelled = pacer_lifecycle::jobs::cancel(&job, 1001.0).unwrap();
    cancelled["endedAt"] = 1001.into();
    store::save(&ctx, &cancelled).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let stored = store::read(&ctx, job["id"].as_str().unwrap()).unwrap();
    assert_eq!(stored["state"], "cancelled");
    assert!(engine.running.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_kind_of_a_later_piece_refuses_with_a_typed_unavailable() {
    let (_d, ctx, engine) = setup(&[]);
    let error = engine
        .start(&ctx, "runner.check", "r", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert!(error.message.contains("S2.7"));
    assert!(store::list(&ctx).is_empty());
    let unknown = engine
        .start(&ctx, "nope", "r", json!({}))
        .await
        .unwrap_err();
    assert_eq!(unknown.code, Code::InvalidInput);
}

#[tokio::test]
async fn recovery_fails_a_job_whose_owner_died_and_keeps_a_live_one() {
    let (_d, ctx, engine) = setup(&[]);
    let base = |id: &str, pid: u64| {
        json!({"id": id, "kind": "test.ok", "target": "t", "state": "running",
          "steps": [{"name": "Work", "state": "running"}, {"name": "After", "state": "pending"}],
          "startedAt": 900, "pid": pid, "cancellable": false})
    };
    store::save(&ctx, &base("dead", 2_000_000_000)).unwrap();
    store::save(&ctx, &base("live", u64::from(std::process::id()))).unwrap();
    assert_eq!(engine.recover(&ctx), 1);
    let dead = store::read(&ctx, "dead").unwrap();
    assert_eq!(dead["state"], "failed");
    assert_eq!(dead["error"]["code"], "interrupted");
    assert_eq!(dead["steps"][0]["state"], "failed");
    assert_eq!(dead["steps"][1]["state"], "skipped");
    assert_eq!(store::read(&ctx, "live").unwrap()["state"], "running");
}

struct Panics;
impl JobHandler for Panics {
    fn kind(&self) -> &'static str {
        "test.panic"
    }
    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        vec!["Work".into()]
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            run.steps.start("Work", None);
            panic!("boom");
        })
    }
}

#[tokio::test]
async fn a_panicking_handler_fails_its_job_and_releases_dedup() {
    let (_d, ctx, engine) = setup(&[]);
    engine.register(Arc::new(Panics));
    let first = engine
        .start(&ctx, "test.panic", "t", json!({}))
        .await
        .unwrap();
    assert_eq!(first["state"], "failed");
    assert_eq!(first["error"]["code"], "internal");
    assert_eq!(first["steps"][0]["state"], "failed");
    assert!(engine.running.lock().unwrap().is_empty());
    let second = engine
        .start(&ctx, "test.panic", "t", json!({}))
        .await
        .unwrap();
    assert_ne!(first["id"], second["id"]);
}
