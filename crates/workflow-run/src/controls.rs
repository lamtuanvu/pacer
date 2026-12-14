//! Compatibility adapter to the extracted orchestration domain.
use crate::model::RunRow;
use pacer_foundation::api::CoreError;
use rusqlite::Connection;
pub fn priority(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    value: &str,
    mode: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::controls::priority::<crate::orchestration_ports::Owner>(
        conn, id, rev, value, mode, now,
    )
    .map(Into::into)
}
pub fn planner(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    value: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::controls::planner::<crate::orchestration_ports::Owner>(
        conn, id, rev, value, now,
    )
    .map(Into::into)
}
pub fn auto(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    auto: Option<bool>,
    strict: Option<Vec<String>>,
    now: f64,
) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::controls::auto::<crate::orchestration_ports::Owner>(
        conn, id, rev, auto, strict, now,
    )
    .map(Into::into)
}
