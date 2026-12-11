//! The engine-owned root work node of a run (`src/workflow/worknode.ts`): one
//! `workflow-root` task per run, `running` while the run lives, with the work policy every
//! step task is delegated under. Its request id `wfroot:<run>` finds it again after a crash.
use crate::db;
use crate::deps::StepTasks;
use crate::model::RunRow;
use pacer_foundation::{
    Ctx,
    api::CoreError,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::AdmissionState;
use pacer_store::{TaskStore, Transition};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

const TERMINAL: [&str; 6] = [
    "done",
    "failed",
    "stopped",
    "limit",
    "partial",
    "needs_input",
];

/// `{allowDelegation, delegationEnforcement: strict, kind, maxDescendants: 1000, maxConcurrent: 64}`.
pub fn root_options() -> Value {
    json!({
        "allowDelegation": true,
        "delegationEnforcement": "strict",
        "kind": "workflow-root",
        "maxDescendants": 1000,
        "maxConcurrent": 64,
    })
}

fn usable(state: &mut AdmissionState, id: &str) -> Result<bool, CoreError> {
    let task = state.read(id).map_err(|e| internal(e.0))?;
    let live = task
        .as_ref()
        .and_then(|t| t["state"].as_str())
        .is_some_and(|s| !TERMINAL.contains(&s));
    Ok(live && state.work(id).map_err(|e| internal(e.0))?.is_some())
}

fn find_root(db: &Connection, run_id: &str) -> Result<Option<String>, CoreError> {
    db.query_row(
        "SELECT id FROM tasks WHERE json_extract(record, '$.kind') = 'workflow-root' AND json_extract(record, '$.requestId') = ? ORDER BY CASE WHEN state IN ('queued', 'running') THEN 0 ELSE 1 END, updated_at DESC LIMIT 1",
        [format!("wfroot:{run_id}")],
        |r| r.get(0),
    )
    .optional()
    .map_err(internal)
}

/// Moves a queued root to running and gives it its work policy, as far as each is missing.
fn activate(state: &mut AdmissionState, id: &str, now: f64) -> Result<(), CoreError> {
    let task = state
        .read(id)
        .map_err(|e| internal(e.0))?
        .ok_or_else(|| internal("root task vanished"))?;
    if task["state"] == "queued" {
        let rev = task["rev"].as_i64().unwrap_or(1);
        state
            .tasks
            .transition(id, rev, now, Transition::StepStart, |t| {
                t["state"] = json!("running");
            })
            .map_err(internal)?;
    }
    state
        .register(id, &root_options(), None, now)
        .map_err(|e| internal(e.0))?;
    Ok(())
}

/// `ensureRootWorkNode`: the run's usable root, a found one made usable, or a new one. Under
/// a per-run lock, so two doors never create two roots for one run.
pub fn ensure_root(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    run: &RunRow,
) -> Result<String, CoreError> {
    let name = format!("wfroot-{}", run.id);
    with_lock(ctx, &name, LockOptions::default(), || {
        let live = db::require_run(db, &run.id)?;
        let mut state = AdmissionState::open(&ctx.pacer_home).map_err(|e| internal(e.0))?;
        if let Some(id) = &live.root_task_id
            && usable(&mut state, id)?
        {
            return Ok(id.clone());
        }
        let found = find_root(db, &live.id)?;
        let reuse = match &found {
            Some(id) => {
                let task = state.read(id).map_err(|e| internal(e.0))?;
                task.as_ref()
                    .and_then(|t| t["state"].as_str())
                    .is_some_and(|s| s == "queued" || s == "running")
            }
            None => false,
        };
        let id = match found.filter(|_| reuse) {
            Some(id) => id,
            None => {
                let id = tasks.new_task_id(ctx);
                let title: String = format!("workflow-root {}", live.id)
                    .chars()
                    .take(60)
                    .collect();
                let record = json!({
                    "rev": 1,
                    "id": id,
                    "createdAt": ctx.now,
                    "title": title,
                    "brief": {"goal": format!("workflow-root {}", live.id), "repo": live.repo},
                    "kind": "workflow-root",
                    "requestedExecutor": null,
                    "timeoutS": 86_400,
                    "state": "queued",
                    "attempts": [],
                    "requestId": format!("wfroot:{}", live.id),
                });
                state
                    .create(&record, None, None, ctx.now)
                    .map_err(|e| internal(e.0))?;
                id
            }
        };
        activate(&mut state, &id, ctx.now)?;
        db::set_root_task_id(db, &live.id, &id)?;
        Ok(id)
    })
    .map_err(internal)?
}

fn root_result(status: &str) -> Value {
    json!({
        "status": status,
        "executor": null,
        "model": null,
        "files": "",
        "report": format!("workflow root {status}"),
        "backend": "direct",
    })
}

/// `settleRootWorkNode`: a live root ends with its run. Best effort; the start-up sweep
/// repeats it for a root a crash left live.
pub fn settle_root(ctx: &Ctx, id: &str, status: &str) {
    let settle = || -> Result<(), String> {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| e.to_string())?;
        let Some(task) = store.read(id).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let rev = task["rev"].as_i64().unwrap_or(1);
        let state = match status {
            "failed" => "failed",
            "stopped" => "stopped",
            _ => "done",
        };
        match task["state"].as_str() {
            Some("running") => {
                store
                    .transition(id, rev, ctx.now, Transition::Settle, |t| {
                        t["state"] = json!(state);
                        t["result"] = root_result(state);
                    })
                    .map_err(|e| e.to_string())?;
            }
            Some("queued") => {
                store
                    .transition(id, rev, ctx.now, Transition::Stop, |t| {
                        t["state"] = json!("stopped");
                        t["result"] = root_result("stopped");
                    })
                    .map_err(|e| e.to_string())?;
            }
            _ => {}
        }
        Ok(())
    };
    if let Err(e) = settle() {
        eprintln!("workflow: root work node {id} not settled: {e}");
    }
}

/// `reconcileOrphanWorkflowRoots`: live `wfroot:` roots no run names (a crash between
/// creating a root and recording it) are stopped; a root younger than a minute may still be
/// on its way to its run. Returns their ids.
pub fn sweep_orphan_roots(ctx: &Ctx, db: &Connection) -> Result<Vec<String>, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT t.id FROM tasks t WHERE t.state IN ('queued', 'running')
               AND json_extract(t.record, '$.kind') = 'workflow-root'
               AND json_extract(t.record, '$.requestId') LIKE 'wfroot:%'
               AND t.created_at < ?
               AND NOT EXISTS (SELECT 1 FROM workflow_runs r WHERE r.root_task_id = t.id)",
        )
        .map_err(internal)?;
    let ids: Vec<String> = stmt
        .query_map([ctx.now - 60.0], |r| r.get(0))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)?;
    for id in &ids {
        settle_root(ctx, id, "stopped");
    }
    Ok(ids)
}
