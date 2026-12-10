#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

struct Fake;
impl Steps for Fake {
    fn doctor<'a>(&'a self, _: &'a Ctx) -> Step<'a> {
        Box::pin(async { Err(not_yet("doctor.run", "test")) })
    }
    fn delegate<'a>(&'a self, _: &'a Ctx, params: Value) -> Step<'a> {
        Box::pin(async move {
            assert_eq!(params["kind"], "debug");
            assert!(
                std::path::Path::new(params["repo"].as_str().unwrap())
                    .join("DIAGNOSTICS.md")
                    .exists()
            );
            Ok(json!({"task_id": "t-none"}))
        })
    }
}

fn home(checks: Value, checked_at: f64) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 5000.0);
    let report = json!({"checkedAt": checked_at, "checks": checks});
    std::fs::create_dir_all(dir.path().join("diagnostics")).unwrap();
    std::fs::write(report_path(&ctx), report.to_string()).unwrap();
    (dir, ctx)
}

fn failing() -> Value {
    json!([{"name": "CLI codex", "level": "fail", "detail": "codex --help exited 1 token=abc", "fix": "reinstall"},
           {"name": "Strategy", "level": "ok", "detail": "fine"}])
}

#[tokio::test]
async fn a_failing_check_becomes_a_task_in_a_scratch_repo() {
    let (_d, ctx) = home(failing(), 4900.0);
    let out = delegate_fix(&ctx, &json!({"check": "CLI codex", "scope": "fix"}), &Fake)
        .await
        .unwrap();
    assert_eq!(out["task"]["task_id"], "t-none");
    assert_eq!(out["check"], "CLI codex");
    let repos: Vec<_> = std::fs::read_dir(scratch_root(&ctx)).unwrap().collect();
    assert_eq!(repos.len(), 1);
    let repo = repos[0].as_ref().unwrap().path();
    assert_eq!(
        std::fs::read_to_string(repo.join(TASK_MARK)).unwrap(),
        "t-none"
    );
    let brief = std::fs::read_to_string(repo.join("DIAGNOSTICS.md")).unwrap();
    assert!(brief.contains("`codex --help`") && brief.contains("reinstall"));
    assert!(!brief.contains("Strategy"), "unrelated checks stay out");
}

#[tokio::test]
async fn refusals_follow_the_typescript_order() {
    let (_d, ctx) = home(failing(), 4900.0);
    let p = |c: &str| json!({"check": c, "scope": "fix"});
    assert_eq!(
        delegate_fix(&ctx, &p("Nope"), &Fake)
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
    assert_eq!(
        delegate_fix(&ctx, &p("Strategy"), &Fake)
            .await
            .unwrap_err()
            .code,
        Code::Conflict
    );
    let (_d, ctx) = home(
        json!([{"name": "X", "level": "fail", "detail": "d", "remedy": {"kind": "internal"}}]),
        4900.0,
    );
    assert_eq!(
        delegate_fix(&ctx, &p("X"), &Fake).await.unwrap_err().code,
        Code::NotAllowed
    );
}

#[tokio::test]
async fn a_stale_report_needs_the_doctor_and_an_unready_delegate_cleans_up() {
    let (_d, ctx) = home(failing(), 10.0);
    let error = delegate_fix(
        &ctx,
        &json!({"check": "CLI codex", "scope": "fix"}),
        &NotYetSteps,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert!(error.message.contains("doctor.run"));
    let (_d, ctx) = home(failing(), 4900.0);
    let error = delegate_fix(
        &ctx,
        &json!({"check": "CLI codex", "scope": "investigate"}),
        &NotYetSteps,
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("task.delegate"));
    assert_eq!(std::fs::read_dir(scratch_root(&ctx)).unwrap().count(), 0);
}
