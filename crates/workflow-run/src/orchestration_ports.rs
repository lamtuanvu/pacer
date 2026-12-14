//! Store adapters for the extracted orchestration domain.
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::schema::{HumanStep, WorkflowDef};
use pacer_workflow_orchestration::{model::*, ports::*};
use rusqlite::{Connection, Transaction};
use serde_json::Value;
pub struct Owner;
row_view!(
    RunRow,
    RunRow,
    copy {
        version,
        rev,
        created_at,
        updated_at,
        auto,
        next_wake_at,
        last_seen_at,
        summary_at,
        meaningful_at
    },
    clone {
        id,
        workflow,
        repo,
        brief,
        title,
        status,
        reason,
        loops,
        planner,
        orchestrator_task_id,
        session_id,
        budget,
        spent,
        orchestrator_state,
        parent_run_id,
        parent_step,
        strict_steps,
        pending_planner,
        step_mode,
        root_task_id,
        branch,
        base_ref,
        base_sha,
        publish_opt_in,
        pr_url,
        conflict,
        priority,
        paused_reason,
        summary,
        letter,
        entry_seed,
        origin,
        project_key
    },
    convert {}
);
row_view!(
    StepKey,
    StepKey,
    copy { attempt },
    clone {
        run_id,
        step_id,
        branch
    },
    convert {}
);
row_view!(
    StepRow,
    StepRow,
    copy {
        started_at,
        ended_at,
        advanced_at
    },
    clone {
        task_id,
        status,
        result,
        error,
        trigger
    },
    convert { key }
);

impl Store for Owner {
    fn complete_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        crate::db::complete_wakeup(db, root_run_id, cause, reference, now)
    }
    fn conflict_rev(id: &str, rev: i64) -> CoreError {
        crate::db::conflict_rev(id, rev)
    }
    fn get_run(db: &Connection, id: &str) -> Result<Option<RunRow>, CoreError> {
        crate::db::get_run(db, id).map(|v| v.map(Into::into))
    }
    fn immediate<T>(
        db: &mut Connection,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        crate::db::immediate::<T>(db, body)
    }
    fn list_runs(db: &Connection, status: Option<&str>) -> Result<Vec<RunRow>, CoreError> {
        crate::db::list_runs(db, status).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn live_runs(db: &Connection) -> Result<Vec<RunRow>, CoreError> {
        crate::db::live_runs(db).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn open(ctx: &Ctx) -> Result<Connection, CoreError> {
        crate::db::open(ctx)
    }
    fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
        crate::db::read_task(db, id)
    }
    fn record_decision(
        db: &Connection,
        key: &StepKey,
        actor: &str,
        kind: &str,
        choice: &str,
        reason: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        crate::db::record_decision(db, &key.into(), actor, kind, choice, reason, now)
    }
    fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError> {
        crate::db::require_run(db, id).map(Into::into)
    }
    fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError> {
        crate::db::root_run_id(db, run_id)
    }
    fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError> {
        crate::db::steps_of_run(db, run_id).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError> {
        crate::db::task_by_request_id(db, request_id)
    }
    fn can_auto_decide(root: &RunRow, step_id: &str, step: &HumanStep) -> bool {
        crate::engine::can_auto_decide(&root.into(), step_id, step)
    }
    fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError> {
        crate::engine::load_def(db, &run.into())
    }
    fn prompt_source(db: &Connection, run: &RunRow, prompt: &str) -> Result<String, CoreError> {
        crate::engine::prompt_source(db, &run.into(), prompt)
    }

    fn revoke_orphans(db: &Connection) -> Result<(), CoreError> {
        crate::grant::revoke_orphans(db)
    }
    fn revoke_turn(db: &Connection, turn: &str) -> Result<(), CoreError> {
        crate::grant::revoke_turn(db, turn)
    }
    fn new_id(prefix: &str) -> String {
        crate::model::new_id(prefix)
    }
    fn num(n: f64) -> Value {
        crate::model::num(n)
    }
    fn step_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StepRow> {
        crate::model::StepRow::from_row(r).map(Into::into)
    }
    fn step_wake_ref(key: &StepKey) -> String {
        crate::model::step_wake_ref(&key.into())
    }
}
