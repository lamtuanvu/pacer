//! Compatibility adapter to the extracted orchestration domain.
use crate::model::RunRow;
use pacer_foundation::api::CoreError;
use rusqlite::Connection;
use serde_json::Value;
pub fn parse(raw: Option<&str>, planning: f64, messages: f64) -> Value {
    pacer_workflow_orchestration::budget::parse::<crate::orchestration_ports::Owner>(
        raw, planning, messages,
    )
}
pub fn limits(run: &RunRow) -> Value {
    pacer_workflow_orchestration::budget::limits::<crate::orchestration_ports::Owner>(&run.into())
}
pub fn spent(run: &RunRow) -> Value {
    pacer_workflow_orchestration::budget::spent::<crate::orchestration_ports::Owner>(&run.into())
}
pub fn allows_turn(conn: &Connection, run: &RunRow) -> Result<bool, CoreError> {
    pacer_workflow_orchestration::budget::allows_turn::<crate::orchestration_ports::Owner>(
        conn,
        &run.into(),
    )
}
pub fn count(conn: &Connection, run: &str, delta: i64, now: f64) -> Result<(), CoreError> {
    pacer_workflow_orchestration::budget::count::<crate::orchestration_ports::Owner>(
        conn, run, delta, now,
    )
}
pub fn block_after_done(conn: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    pacer_workflow_orchestration::budget::block_after_done::<crate::orchestration_ports::Owner>(
        conn, run, now,
    )
}
pub fn set(
    conn: &mut Connection,
    run: &str,
    rev: i64,
    planning: Option<i64>,
    messages: Option<i64>,
    now: f64,
) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::budget::set::<crate::orchestration_ports::Owner>(
        conn, run, rev, planning, messages, now,
    )
    .map(Into::into)
}
pub fn allows_message(conn: &Connection, run: &str) -> Result<bool, CoreError> {
    pacer_workflow_orchestration::budget::allows_message::<crate::orchestration_ports::Owner>(
        conn, run,
    )
}
pub fn count_message(conn: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    pacer_workflow_orchestration::budget::count_message::<crate::orchestration_ports::Owner>(
        conn, run, now,
    )
}
