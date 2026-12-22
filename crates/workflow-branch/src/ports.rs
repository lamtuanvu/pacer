//! Ports implemented by workflow-run, which owns decoding, transactions and engine transitions.
use crate::model::{RunRow, StepKey, StepRow};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::schema::WorkflowDef;
use rusqlite::{Connection, Transaction};
use serde_json::Value;
#[derive(Default)]
pub struct StepPatch {
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub ended_at: Option<f64>,
    pub advanced_at: Option<f64>,
}
pub trait Effects: Default {
    fn publish(&mut self, run: &str);
}
#[allow(clippy::too_many_arguments)]
pub trait Store {
    type Effects: Effects;
    type Advanced;
    fn complete_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError>;
    fn enqueue_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError>;
    fn get_step(db: &Connection, key: &StepKey) -> Result<Option<StepRow>, CoreError>;
    fn immediate<T>(
        db: &mut Connection,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError>;
    fn list_runs(db: &Connection, status: Option<&str>) -> Result<Vec<RunRow>, CoreError>;
    fn live_runs(db: &Connection) -> Result<Vec<RunRow>, CoreError>;
    fn mark_advanced(db: &Connection, key: &StepKey, now: f64) -> Result<(), CoreError>;
    fn open(ctx: &Ctx) -> Result<Connection, CoreError>;
    fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError>;
    fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError>;
    fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError>;
    fn set_step_from(
        db: &Connection,
        key: &StepKey,
        from: &str,
        patch: &StepPatch,
        now: f64,
    ) -> Result<bool, CoreError>;
    fn step_by_task(db: &Connection, task_id: &str) -> Result<Option<StepRow>, CoreError>;
    fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError>;
    fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError>;
    fn advance_tx(
        tx: &Transaction<'_>,
        def: &WorkflowDef,
        settled: &StepRow,
        result: Option<&Value>,
        now: f64,
        fx: &mut Self::Effects,
    ) -> Result<Self::Advanced, CoreError>;
    /// A settled fan-out branch row goes through its join (`joinFanout`), never through its own
    /// edges. Returns false when the row's step is not a fan-out.
    fn join_fanout_tx(
        tx: &Transaction<'_>,
        def: &WorkflowDef,
        row: &StepRow,
        now: f64,
        fx: &mut Self::Effects,
    ) -> Result<bool, CoreError>;
    fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError>;
    fn settle_task_tx(
        tx: &Transaction<'_>,
        task_id: &str,
        now: f64,
        fx: &mut Self::Effects,
    ) -> Result<bool, CoreError>;
    fn entity_value(run: &RunRow) -> Value;
    fn new_task_id(ctx: &Ctx) -> Result<String, CoreError>;
    fn step_wake_ref(key: &StepKey) -> String;
}
