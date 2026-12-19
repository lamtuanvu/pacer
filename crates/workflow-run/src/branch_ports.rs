//! Store adapters for the extracted branch domain.
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::schema::WorkflowDef;
use pacer_workflow_branch::{model::*, ports::*};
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

impl Effects for crate::engine::Effects {
    fn publish(&mut self, run: &str) {
        self.publish(run);
    }
}
impl From<&StepPatch> for crate::db::StepPatch {
    fn from(v: &StepPatch) -> Self {
        Self {
            status: v.status.clone(),
            result: v.result.clone(),
            error: v.error.clone(),
            ended_at: v.ended_at,
            advanced_at: v.advanced_at,
        }
    }
}
impl Store for Owner {
    type Effects = crate::engine::Effects;
    type Advanced = crate::engine::Advanced;
    fn complete_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        crate::db::complete_wakeup(db, root_run_id, cause, reference, now)
    }
    fn enqueue_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        crate::db::enqueue_wakeup(db, root_run_id, cause, reference, now)
    }
    fn get_step(db: &Connection, key: &StepKey) -> Result<Option<StepRow>, CoreError> {
        crate::db::get_step(db, &key.into()).map(|v| v.map(Into::into))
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
    fn mark_advanced(db: &Connection, key: &StepKey, now: f64) -> Result<(), CoreError> {
        crate::db::mark_advanced(db, &key.into(), now)
    }
    fn open(ctx: &Ctx) -> Result<Connection, CoreError> {
        crate::db::open(ctx)
    }
    fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
        crate::db::read_task(db, id)
    }
    fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError> {
        crate::db::require_run(db, id).map(Into::into)
    }
    fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError> {
        crate::db::root_run_id(db, run_id)
    }
    fn set_step_from(
        db: &Connection,
        key: &StepKey,
        from: &str,
        patch: &StepPatch,
        now: f64,
    ) -> Result<bool, CoreError> {
        crate::db::set_step_from(db, &key.into(), from, &patch.into(), now)
    }
    fn step_by_task(db: &Connection, task_id: &str) -> Result<Option<StepRow>, CoreError> {
        crate::db::step_by_task(db, task_id).map(|v| v.map(Into::into))
    }
    fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError> {
        crate::db::steps_of_run(db, run_id).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError> {
        crate::db::task_by_request_id(db, request_id)
    }
    fn advance_tx(
        tx: &Transaction<'_>,
        def: &WorkflowDef,
        settled: &StepRow,
        result: Option<&Value>,
        now: f64,
        fx: &mut Self::Effects,
    ) -> Result<Self::Advanced, CoreError> {
        crate::engine::advance_tx(tx, def, &settled.into(), result, now, fx)
    }
    fn join_fanout_tx(
        tx: &Transaction<'_>,
        def: &WorkflowDef,
        row: &StepRow,
        now: f64,
        fx: &mut Self::Effects,
    ) -> Result<bool, CoreError> {
        let Some(pacer_workflow::schema::StepDef::Fanout(fanout)) = def.steps.get(&row.key.step_id)
        else {
            return Ok(false);
        };
        crate::fanout::join_tx(tx, def, &row.into(), fanout, now, fx)?;
        Ok(true)
    }
    fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError> {
        crate::engine::load_def(db, &run.into())
    }
    fn settle_task_tx(
        tx: &Transaction<'_>,
        task_id: &str,
        now: f64,
        fx: &mut Self::Effects,
    ) -> Result<bool, CoreError> {
        crate::engine::settle_task_tx(tx, task_id, now, fx)
    }
    fn entity_value(run: &RunRow) -> Value {
        crate::model::RunRow::from(run).entity_value()
    }
    fn new_task_id(ctx: &Ctx) -> Result<String, CoreError> {
        Ok(crate::deps::step_tasks()?.new_task_id(ctx))
    }
    fn step_wake_ref(key: &StepKey) -> String {
        crate::model::step_wake_ref(&key.into())
    }
}
