//! Compatibility adapter to the extracted orchestration domain.
use pacer_foundation::{Ctx, api::CoreError};
pub use pacer_workflow_orchestration::turns::Turn;
use rusqlite::Connection;

pub fn start(ctx: &Ctx, conn: &mut Connection, run_id: &str) -> Result<Option<Turn>, CoreError> {
    pacer_workflow_orchestration::turns::start::<crate::orchestration_ports::Owner>(
        ctx, conn, run_id,
    )
}
pub fn settle(
    conn: &mut Connection,
    id: &str,
    status: &str,
    reason: Option<&str>,
    refund: bool,
    now: f64,
) -> Result<(), CoreError> {
    pacer_workflow_orchestration::turns::settle::<crate::orchestration_ports::Owner>(
        conn, id, status, reason, refund, now,
    )
}
pub fn retry(
    conn: &mut Connection,
    run_id: &str,
    rev: i64,
    now: f64,
) -> Result<crate::model::RunRow, CoreError> {
    pacer_workflow_orchestration::turns::retry::<crate::orchestration_ports::Owner>(
        conn, run_id, rev, now,
    )
    .map(Into::into)
}
pub fn recover(conn: &mut Connection, now: f64) -> Result<usize, CoreError> {
    pacer_workflow_orchestration::turns::recover::<crate::orchestration_ports::Owner>(conn, now)
}
pub fn reap(
    ctx: &Ctx,
    conn: &mut Connection,
    tasks: &dyn crate::StepTasks,
) -> Result<(), CoreError> {
    pacer_workflow_orchestration::turns::reap::<crate::orchestration_ports::Owner>(ctx, conn, tasks)
}

pub use pacer_workflow_orchestration::turns::get;
pub use pacer_workflow_orchestration::turns::live;
