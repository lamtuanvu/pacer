//! Ports implemented by workflow-run, which owns decoding, transactions and engine transitions.
use crate::model::{RunRow, StepKey, StepRow};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::schema::{HumanStep, WorkflowDef};
use rusqlite::{Connection, Transaction};
use serde_json::Value;
#[allow(clippy::too_many_arguments)]
pub trait Store {
    fn complete_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError>;
    fn conflict_rev(id: &str, rev: i64) -> CoreError;
    fn get_run(db: &Connection, id: &str) -> Result<Option<RunRow>, CoreError>;
    fn immediate<T>(
        db: &mut Connection,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError>;
    fn list_runs(db: &Connection, status: Option<&str>) -> Result<Vec<RunRow>, CoreError>;
    fn live_runs(db: &Connection) -> Result<Vec<RunRow>, CoreError>;
    fn open(ctx: &Ctx) -> Result<Connection, CoreError>;
    fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError>;
    fn record_decision(
        db: &Connection,
        key: &StepKey,
        actor: &str,
        kind: &str,
        choice: &str,
        reason: &str,
        now: f64,
    ) -> Result<(), CoreError>;
    fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError>;
    fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError>;
    fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError>;
    fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError>;
    fn can_auto_decide(root: &RunRow, step_id: &str, step: &HumanStep) -> bool;
    fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError>;
    fn prompt_source(db: &Connection, run: &RunRow, prompt: &str) -> Result<String, CoreError>;
    fn revoke_orphans(db: &Connection) -> Result<(), CoreError>;
    fn revoke_turn(db: &Connection, turn: &str) -> Result<(), CoreError>;
    fn new_id(prefix: &str) -> String;
    fn num(n: f64) -> Value;
    fn step_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StepRow>;
    fn step_wake_ref(key: &StepKey) -> String;
}
