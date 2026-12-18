#![allow(clippy::unwrap_used)]
//! R56 (K2): the daily run archives a settled, reviewed task without a worktree, expires
//! drafts, trims the change log, and `task.restore` reverses the archive.
mod support;
use pacer_cleanup::{maintain, prune_task_changes, retention_days};
use pacer_store::TaskStore;
use serde_json::json;
use std::fs;
use support::{Fx, NOW, id};

fn old_task(fx: &Fx, n: usize, settled_days_ago: f64) -> String {
    old_task_with(fx, n, settled_days_ago, json!({}))
}

fn old_task_with(fx: &Fx, n: usize, settled_days_ago: f64, extra: serde_json::Value) -> String {
    let tid = id(n);
    let at = NOW - settled_days_ago * 86_400.0;
    let mut task = json!({"createdAt": at - 60.0, "settledAt": at, "attempts": [{"startedAt": at - 60.0, "endedAt": at}]});
    for (k, v) in extra.as_object().unwrap() {
        task[k] = v.clone();
    }
    fx.task(&tid, &fx.worktrees().join("none").join(&tid), task);
    tid
}

#[test]
fn k2_a_task_settled_fifteen_days_ago_is_archived_and_restore_reverses_it() {
    let fx = Fx::new();
    let (old, fresh) = (old_task(&fx, 1, 15.0), old_task(&fx, 2, 3.0));
    let tasks = fx.ctx.pacer_home.join("tasks");
    fs::create_dir_all(&tasks).unwrap();
    fs::write(tasks.join(format!("{old}.log")), "line\n".repeat(200)).unwrap();
    let done = maintain(&fx.ctx).unwrap();
    let archived = done.archived.unwrap();
    assert_eq!(archived.tasks.len(), 1, "{:?}", archived.tasks);
    assert_eq!(archived.tasks[0].id, old);
    assert_eq!(fx.read(&old)["archived"], true);
    assert!(fx.read(&fresh).get("archived").is_none());
    assert!(!tasks.join(format!("{old}.log")).exists());
    let gz = archived.tasks[0].archive_path.join(format!("{old}.log.gz"));
    assert!(gz.exists());
    let restored = TaskStore::open(&fx.ctx.pacer_home)
        .unwrap()
        .restore(&old, NOW)
        .unwrap();
    assert!(restored.get("archived").is_none());
    assert!(tasks.join(format!("{old}.log")).exists());
}

#[test]
fn retention_zero_turns_archiving_off_and_a_missing_strategy_defaults_to_fourteen() {
    let fx = Fx::new();
    assert_eq!(retention_days(&fx.ctx).unwrap(), 14);
    let old = old_task(&fx, 3, 30.0);
    fs::write(
        fx.ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\ntask_retention_days: 0\n",
    )
    .unwrap();
    assert_eq!(retention_days(&fx.ctx).unwrap(), 0);
    let done = maintain(&fx.ctx).unwrap();
    assert!(done.archived.unwrap().tasks.is_empty());
    assert!(fx.read(&old).get("archived").is_none());
}

#[test]
fn a_live_workflow_run_keeps_only_the_tasks_it_holds() {
    let fx = Fx::new();
    // A verdict releases a task, so the held one is dismissed without one.
    let unreviewed = json!({"review": null, "dismissed": true});
    let held = old_task_with(&fx, 4, 30.0, unreviewed.clone());
    let other = old_task_with(&fx, 6, 30.0, unreviewed);
    TaskStore::open(&fx.ctx.pacer_home)
        .unwrap()
        .connection()
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE workflow_steps(run_id TEXT, step_id TEXT, task_id TEXT, branch TEXT, status TEXT, result TEXT);
             CREATE TABLE workflow_runs(id TEXT, workflow TEXT, version INTEGER, status TEXT, conflict TEXT);
             CREATE TABLE workflow_defs(id TEXT, version INTEGER, def TEXT);
             INSERT INTO workflow_runs VALUES ('r', 'w', 1, 'running', '[{{\"taskId\":\"{held}\",\"resolutionTaskId\":\"x\"}}]');"
        ))
        .unwrap();
    let done = maintain(&fx.ctx).unwrap();
    let ids: Vec<_> = done
        .archived
        .unwrap()
        .tasks
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, std::slice::from_ref(&other));
    assert!(fx.read(&held).get("archived").is_none());
    assert_eq!(fx.read(&other)["archived"], true);
}

#[test]
fn the_change_log_keeps_a_week_and_a_bounded_number_of_rows() {
    let fx = Fx::new();
    let _ = old_task(&fx, 5, 1.0);
    let mut store = TaskStore::open(&fx.ctx.pacer_home).unwrap();
    let db = store.connection().unwrap();
    db.execute("DELETE FROM task_changes", []).unwrap();
    for (i, age_days) in [10.0, 9.0, 2.0, 1.0, 0.5].iter().enumerate() {
        db.execute(
            "INSERT INTO task_changes(task_id,rev,state,at) VALUES (?1,?2,'done',?3)",
            (id(5), i as i64, NOW - age_days * 86_400.0),
        )
        .unwrap();
    }
    assert_eq!(prune_task_changes(&fx.ctx, 7.0, 100_000).unwrap(), 2);
    assert_eq!(prune_task_changes(&fx.ctx, 7.0, 2).unwrap(), 1);
    let left: i64 = TaskStore::open(&fx.ctx.pacer_home)
        .unwrap()
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 2);
}
