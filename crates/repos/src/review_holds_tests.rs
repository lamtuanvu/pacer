#![allow(clippy::unwrap_used)]
use super::review_holds;
use pacer_store::TaskStore;
use serde_json::{Value, json};

fn home() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn seed(home: &std::path::Path, sql: &str) {
    TaskStore::open(home)
        .unwrap()
        .connection()
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE workflow_steps(run_id TEXT, step_id TEXT, task_id TEXT, branch TEXT, status TEXT, result TEXT);
             CREATE TABLE workflow_runs(id TEXT, workflow TEXT, version INTEGER, status TEXT, conflict TEXT);
             CREATE TABLE workflow_defs(id TEXT, version INTEGER, def TEXT);
             {sql}"
        ))
        .unwrap();
}

fn task(id: &str, extra: Value) -> Value {
    let mut t = json!({"id": id, "state": "done"});
    for (k, v) in extra.as_object().unwrap() {
        t[k] = v.clone();
    }
    t
}

const DEF: &str = r#"{"steps":{"a":{"type":"agent","kind":"feature"},"n":{"type":"agent","kind":"research"},"f":{"type":"fanout","each":{"kind":"tests"}}}}"#;

fn waiting_step(step: &str, branch: &str, run_status: &str) -> String {
    format!(
        "INSERT INTO workflow_defs VALUES ('w', 1, '{DEF}');
         INSERT INTO workflow_runs VALUES ('r', 'w', 1, '{run_status}', NULL);
         INSERT INTO workflow_steps VALUES ('r', '{step}', 't1', '{branch}', 'waiting', '{{}}');"
    )
}

#[test]
fn no_store_or_no_workflow_tables_hold_nothing() {
    let dir = home();
    assert_eq!(review_holds(dir.path(), &task("t1", json!({}))), Ok(false));
    TaskStore::open(dir.path()).unwrap();
    assert_eq!(review_holds(dir.path(), &task("t1", json!({}))), Ok(false));
}

#[test]
fn a_code_step_waiting_for_review_in_a_live_run_holds_its_task() {
    let dir = home();
    seed(dir.path(), &waiting_step("a", "", "running"));
    assert_eq!(review_holds(dir.path(), &task("t1", json!({}))), Ok(true));
    assert_eq!(review_holds(dir.path(), &task("t2", json!({}))), Ok(false));
    // A verdict, a retry or a failed task release it.
    assert_eq!(
        review_holds(
            dir.path(),
            &task("t1", json!({"review": {"verdict": "accept"}}))
        ),
        Ok(false)
    );
    assert_eq!(
        review_holds(dir.path(), &task("t1", json!({"retriedBy": "t9"}))),
        Ok(false)
    );
    for state in ["failed", "stopped", "limit"] {
        assert_eq!(
            review_holds(dir.path(), &task("t1", json!({"state": state}))),
            Ok(false)
        );
    }
}

#[test]
fn a_finished_run_a_non_code_step_or_a_branchless_fanout_hold_nothing() {
    for (step, branch, run) in [
        ("a", "", "done"),
        ("a", "", "cancelled"),
        ("n", "", "running"),
        ("f", "", "running"),
    ] {
        let dir = home();
        seed(dir.path(), &waiting_step(step, branch, run));
        assert_eq!(
            review_holds(dir.path(), &task("t1", json!({}))),
            Ok(false),
            "{step} {run}"
        );
    }
    let dir = home();
    seed(dir.path(), &waiting_step("f", "b1", "waiting"));
    assert_eq!(review_holds(dir.path(), &task("t1", json!({}))), Ok(true));
}

#[test]
fn an_open_conflict_holds_both_tasks_until_the_run_ends() {
    let dir = home();
    seed(
        dir.path(),
        "INSERT INTO workflow_runs VALUES ('r', 'w', 1, 'waiting', '[{\"taskId\":\"t1\",\"resolutionTaskId\":\"t2\"}]');",
    );
    for id in ["t1", "t2"] {
        assert_eq!(
            review_holds(dir.path(), &task(id, json!({}))),
            Ok(true),
            "{id}"
        );
    }
    assert_eq!(review_holds(dir.path(), &task("t3", json!({}))), Ok(false));
    TaskStore::open(dir.path())
        .unwrap()
        .connection()
        .unwrap()
        .execute("UPDATE workflow_runs SET status = 'done'", [])
        .unwrap();
    assert_eq!(review_holds(dir.path(), &task("t1", json!({}))), Ok(false));
}

#[test]
fn corrupt_workflow_state_is_an_error_never_a_release() {
    for sql in [
        "INSERT INTO workflow_runs VALUES ('r', 'w', 1, 'running', 'not json');",
        "INSERT INTO workflow_runs VALUES ('r', 'w', 1, 'running', '{\"a\":1}');",
        "INSERT INTO workflow_defs VALUES ('w', 1, 'not json');
         INSERT INTO workflow_runs VALUES ('r', 'w', 1, 'running', NULL);
         INSERT INTO workflow_steps VALUES ('r', 'a', 't1', '', 'waiting', '{}');",
    ] {
        let dir = home();
        seed(dir.path(), sql);
        assert!(
            review_holds(dir.path(), &task("t1", json!({}))).is_err(),
            "{sql}"
        );
    }
}

#[test]
fn a_database_without_the_conflict_column_has_no_conflicts_but_keeps_the_step_rule() {
    let dir = home();
    TaskStore::open(dir.path())
        .unwrap()
        .connection()
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE workflow_steps(run_id TEXT, step_id TEXT, task_id TEXT, branch TEXT, status TEXT, result TEXT);
             CREATE TABLE workflow_runs(id TEXT, workflow TEXT, version INTEGER, status TEXT);
             CREATE TABLE workflow_defs(id TEXT, version INTEGER, def TEXT);
             INSERT INTO workflow_defs VALUES ('w', 1, '{DEF}');
             INSERT INTO workflow_runs VALUES ('r', 'w', 1, 'running');
             INSERT INTO workflow_steps VALUES ('r', 'a', 't1', '', 'waiting', '{{}}');"
        ))
        .unwrap();
    assert_eq!(review_holds(dir.path(), &task("t1", json!({}))), Ok(true));
    assert_eq!(review_holds(dir.path(), &task("t2", json!({}))), Ok(false));
}
