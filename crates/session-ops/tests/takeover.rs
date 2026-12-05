#![allow(clippy::unwrap_used)]

use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::lifecycle::{AdmitExtras, admit_with};
use pacer_session_ops::takeover::{hand_back_task, parse_opencode_sessions};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

const TASK: &str = "t-20231114-010203-beef";

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    let home = dir.path();
    let pacer_home = home.join(".pacer");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&pacer_home)
        .unwrap();
    Ctx::with(home.into(), pacer_home, HashMap::new(), 1_700_000_000.0)
}

#[test]
fn parse_opencode_sessions_selects_newest_matching_title() {
    let rows = json!([
        {"id":"old","title":"pacer t","time":{"updated":10}},
        {"id":"new","title":"pacer t","time":{"updated":20}},
        {"id":"other","title":"pacer other","time":{"updated":50}}
    ]);
    assert_eq!(
        parse_opencode_sessions(&rows.to_string(), "t").as_deref(),
        Some("new")
    );
}

#[test]
fn hand_back_writes_done_report_and_refuses_non_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(&dir);
    let run_dir = dir.path().join("run");
    fs::create_dir_all(&run_dir).unwrap();
    let record = json!({
        "id": TASK, "rev": 1, "state": "running",
        "brief": {"goal":"g","repo":"/r"}, "createdAt": 1, "attempts": [],
        "run": {"dir": run_dir.to_string_lossy(), "attempt": 1, "executor": "codex"}
    });
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(ctx.pacer_home.join("tasks"))
        .unwrap();
    fs::write(
        ctx.pacer_home.join("tasks").join(format!("{TASK}.json")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.reconcile_json().unwrap();
    let err = hand_back_task(&ctx, TASK, "cli:test").unwrap_err();
    assert_eq!(err.code, Code::Conflict);

    let mut task = TaskStore::open(&ctx.pacer_home)
        .unwrap()
        .read(TASK)
        .unwrap()
        .unwrap();
    if let Some(run) = task.get_mut("run").and_then(Value::as_object_mut) {
        run.insert("takeover".into(), json!(true));
    }
    task["takeover"] = json!({"state":"driving","sessionId":"sid"});
    fs::write(
        ctx.pacer_home.join("tasks").join(format!("{TASK}.json")),
        serde_json::to_vec(&task).unwrap(),
    )
    .unwrap();
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.reconcile_json().unwrap();

    let reply = hand_back_task(&ctx, TASK, "cli:test").unwrap();
    assert_eq!(reply, json!({"id": TASK, "state": "handed_back"}));
    let report: Value =
        serde_json::from_slice(&fs::read(run_dir.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["status"], "done");
    assert_eq!(report["summary"], "Handed back by cli:test");
}

#[test]
fn takeover_refuses_missing_agent_session_via_admission() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(&dir);
    let run_dir = dir.path().join("run");
    fs::create_dir_all(&run_dir).unwrap();
    let record = json!({
        "id": TASK, "rev": 1, "state": "running",
        "brief": {"goal":"g","repo":"/r"}, "createdAt": 1, "attempts": [],
        "run": {"dir": run_dir.to_string_lossy(), "attempt": 1, "executor": "codex", "workdir": "/wt", "startedAt": 1.0, "mode": "current", "logFile": "/log"}
    });
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(ctx.pacer_home.join("tasks"))
        .unwrap();
    fs::write(
        ctx.pacer_home.join("tasks").join(format!("{TASK}.json")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.reconcile_json().unwrap();
    let err = admit_with(
        &ctx,
        "task.takeover",
        &json!({"id": TASK}),
        &AdmitExtras::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::Conflict);
}
