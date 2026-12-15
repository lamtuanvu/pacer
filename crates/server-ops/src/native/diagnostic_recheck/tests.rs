#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

type Step<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, CoreError>> + Send + 'a>>;

/// A doctor that answers a fixed report, or fails.
struct Rerun(Option<Value>);
impl Steps for Rerun {
    fn doctor<'a>(&'a self, _: &'a Ctx) -> Step<'a> {
        Box::pin(async move {
            self.0
                .clone()
                .ok_or_else(|| CoreError::new(Code::Unavailable, "doctor is down"))
        })
    }
    fn delegate<'a>(&'a self, _: &'a Ctx, _: Value) -> Step<'a> {
        Box::pin(async { unreachable!("the recheck never delegates") })
    }
}

fn home(accepted: bool) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 5000.0);
    let id = "t-20261216-000000-abcd";
    let mut task = json!({"id": id, "rev": 1, "state": "done", "createdAt": 1.0,
        "attempts": [], "brief": {"repo": "/r", "title": "Fix", "goal": "g"},
        "diagnosticCheck": "Executor"});
    task["review"] = json!({"accepted": accepted, "at": 4000.0});
    pacer_store::TaskStore::open(dir.path())
        .unwrap()
        .insert(&task, 1.0)
        .unwrap();
    (dir, ctx)
}

const ID: &str = "t-20261216-000000-abcd";

fn activity(ctx: &Ctx) -> Vec<Value> {
    pacer_store::read_activity(ctx, &Default::default())
        .unwrap()
        .entries
}

fn recheck_of(ctx: &Ctx) -> Value {
    pacer_store::TaskStore::open(&ctx.pacer_home)
        .unwrap()
        .read(ID)
        .unwrap()
        .unwrap()["diagnosticRecheck"]
        .clone()
}

#[tokio::test]
async fn a_check_that_passes_is_fixed_and_rechecked() {
    let (_d, ctx) = home(true);
    let rerun = Rerun(Some(
        json!({"checks": [{"name": "Executor", "level": "ok", "detail": "fine"}]}),
    ));
    recheck_after_accept(&ctx, ID, &rerun).await;
    let stored = recheck_of(&ctx);
    assert_eq!(stored["passed"], true, "{stored}");
    assert_eq!(stored["level"], "ok", "{stored}");
    assert_eq!(stored["detail"], "fine", "{stored}");
    let texts: Vec<_> = activity(&ctx).iter().map(|e| e["text"].clone()).collect();
    assert!(
        texts.contains(&json!("Fixed and rechecked · Executor")),
        "{texts:?}"
    );
    assert!(
        texts.contains(&json!("Configuration changed · diagnostics")),
        "{texts:?}"
    );
}

#[tokio::test]
async fn a_check_that_still_fails_says_why() {
    let (_d, ctx) = home(true);
    let rerun = Rerun(Some(
        json!({"checks": [{"name": "Executor", "level": "fail", "detail": "still broken"}]}),
    ));
    recheck_after_accept(&ctx, ID, &rerun).await;
    let stored = recheck_of(&ctx);
    assert_eq!(stored["passed"], false, "{stored}");
    assert_eq!(stored["level"], "fail", "{stored}");
    let entries = activity(&ctx);
    let line = entries.iter().find(|e| e["taskId"] == ID).unwrap();
    assert_eq!(line["level"], "warn");
    assert_eq!(
        line["text"],
        "Still failing after fix · Executor: still broken"
    );
}

#[tokio::test]
async fn a_check_reported_only_while_failing_is_fixed_when_it_is_absent() {
    let (_d, ctx) = home(true);
    let rerun = Rerun(Some(
        json!({"checks": [{"name": "Strategy", "level": "ok", "detail": "fine"}]}),
    ));
    recheck_after_accept(&ctx, ID, &rerun).await;
    let stored = recheck_of(&ctx);
    assert_eq!(stored["passed"], true, "{stored}");
    assert_eq!(stored["level"], Value::Null, "{stored}");
    assert_eq!(stored["detail"], "The check no longer reports a problem.");
    // Without a healthy strategy the absence proves nothing.
    let (_d, ctx) = home(true);
    let rerun = Rerun(Some(json!({"checks": []})));
    recheck_after_accept(&ctx, ID, &rerun).await;
    let stored = recheck_of(&ctx);
    assert_eq!(stored["passed"], false, "{stored}");
    assert!(
        stored["detail"]
            .as_str()
            .unwrap()
            .starts_with("The check did not run.")
    );
}

#[tokio::test]
async fn a_rejected_review_or_a_plain_task_rechecks_nothing() {
    let (_d, ctx) = home(false);
    let rerun = Rerun(Some(json!({"checks": []})));
    recheck_after_accept(&ctx, ID, &rerun).await;
    assert_eq!(recheck_of(&ctx), Value::Null);
    assert!(activity(&ctx).is_empty());
}

#[tokio::test]
async fn a_doctor_that_cannot_run_is_an_activity_line_not_an_error() {
    let (_d, ctx) = home(true);
    recheck_after_accept(&ctx, ID, &Rerun(None)).await;
    assert_eq!(recheck_of(&ctx), Value::Null);
    let entries = activity(&ctx);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(
        entries[0]["text"],
        "Diagnostics recheck failed: doctor is down"
    );
    assert_eq!(entries[0]["taskId"], ID);
}
