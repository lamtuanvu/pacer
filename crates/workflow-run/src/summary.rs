//! Run-owner adapters for orchestrator summaries.
use crate::model::RunRow;
use pacer_foundation::api::CoreError;
pub use pacer_workflow_orchestration::summary::{MAX_BYTES, cap, trim};
use rusqlite::Connection;
pub fn seen(conn: &mut Connection, id: &str, now: f64) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::summary::seen::<crate::orchestration_ports::Owner>(conn, id, now)
        .map(Into::into)
}
pub fn store(
    conn: &mut Connection,
    id: &str,
    text: &str,
    reason: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::summary::store::<crate::orchestration_ports::Owner>(
        conn, id, text, reason, now,
    )
    .map(Into::into)
}
