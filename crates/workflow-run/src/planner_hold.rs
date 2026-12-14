//! Compatibility adapter to the extracted orchestration domain.
use crate::model::RunRow;
use pacer_foundation::{Ctx, api::CoreError};
pub use pacer_workflow_orchestration::planner_hold::Hold;
use rusqlite::Connection;

pub fn defer(conn: &Connection, run: &RunRow, hold: &Hold, now: f64) -> Result<(), CoreError> {
    pacer_workflow_orchestration::planner_hold::defer(conn, &run.into(), hold, now)
}

pub fn settle(ctx: &Ctx, conn: &mut Connection, id: &str, planner: &str) -> Result<(), CoreError> {
    pacer_workflow_orchestration::planner_hold::settle::<crate::orchestration_ports::Owner>(
        ctx, conn, id, planner,
    )
}

pub use pacer_workflow_orchestration::planner_hold::budget_refusal;
pub use pacer_workflow_orchestration::planner_hold::check;
pub use pacer_workflow_orchestration::planner_hold::runner_id;
