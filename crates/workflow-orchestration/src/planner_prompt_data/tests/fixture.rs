#![allow(unused_variables)]
use crate::{
    model::{RunRow, StepKey, StepRow},
    ports::Store,
};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::{
    defs::{self, internal},
    schema::{HumanStep, WorkflowDef},
};
use rusqlite::{Connection, Transaction};
use serde_json::Value;
pub(super) struct Fixture;
impl Store for Fixture {
    fn complete_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn conflict_rev(id: &str, rev: i64) -> CoreError {
        unreachable!("prompt fixture does not use this port")
    }
    fn get_run(db: &Connection, id: &str) -> Result<Option<RunRow>, CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn immediate<T>(
        db: &mut Connection,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn list_runs(db: &Connection, status: Option<&str>) -> Result<Vec<RunRow>, CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn live_runs(db: &Connection) -> Result<Vec<RunRow>, CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn open(ctx: &Ctx) -> Result<Connection, CoreError> {
        let db = Connection::open_in_memory().map_err(internal)?;
        defs::ensure_schema(&db)?;
        Ok(db)
    }
    fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
        unreachable!("prompt fixture does not use this port")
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
        unreachable!("prompt fixture does not use this port")
    }
    fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError> {
        db.query_row("SELECT * FROM workflow_runs WHERE id = ?", [id], |r| {
            Ok(RunRow {
                id: r.get("id")?,
                workflow: r.get("workflow")?,
                version: r.get("version")?,
                repo: r.get("repo")?,
                brief: r.get("brief")?,
                title: r.get("title")?,
                status: r.get("status")?,
                ..Default::default()
            })
        })
        .map_err(internal)
    }
    fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError> {
        let mut stmt = db
            .prepare("SELECT * FROM workflow_steps WHERE run_id = ?")
            .map_err(internal)?;
        stmt.query_map([run_id], Self::step_from_row)
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)
    }
    fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn can_auto_decide(root: &RunRow, step_id: &str, step: &HumanStep) -> bool {
        unreachable!("prompt fixture does not use this port")
    }
    fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError> {
        Ok(defs::find(db, &run.workflow, run.version)?
            .and_then(|r| WorkflowDef::from_json(&r.def).ok()))
    }
    fn prompt_source(db: &Connection, run: &RunRow, prompt: &str) -> Result<String, CoreError> {
        Ok(prompt.into())
    }

    fn revoke_orphans(db: &Connection) -> Result<(), CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn revoke_turn(db: &Connection, turn: &str) -> Result<(), CoreError> {
        unreachable!("prompt fixture does not use this port")
    }
    fn new_id(prefix: &str) -> String {
        unreachable!("prompt fixture does not use this port")
    }
    fn num(n: f64) -> Value {
        unreachable!("prompt fixture does not use this port")
    }
    fn step_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StepRow> {
        Ok(StepRow {
            key: StepKey {
                run_id: r.get("run_id")?,
                step_id: r.get("step_id")?,
                attempt: r.get("attempt")?,
                branch: r.get("branch")?,
            },
            task_id: r.get("task_id")?,
            status: r.get("status")?,
            result: None,
            error: None,
            started_at: r.get("started_at")?,
            ended_at: None,
            advanced_at: None,
            trigger: None,
        })
    }
    fn step_wake_ref(key: &StepKey) -> String {
        format!("{}/{}#{}", key.run_id, key.step_id, key.attempt)
    }
}
