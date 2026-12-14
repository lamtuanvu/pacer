//! Compatibility adapter to the extracted orchestration domain.
use crate::model::RunRow;
use pacer_foundation::api::CoreError;
pub use pacer_workflow_orchestration::pacing::ModeReader;
use rusqlite::Connection;

pub fn sync(conn: &Connection, run: &RunRow, mode: &str, now: f64) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::pacing::sync::<crate::orchestration_ports::Owner>(
        conn,
        &run.into(),
        mode,
        now,
    )
    .map(Into::into)
}

pub fn apply(conn: &mut Connection, mode: &str, now: f64) -> Result<(), CoreError> {
    pacer_workflow_orchestration::pacing::apply::<crate::orchestration_ports::Owner>(
        conn, mode, now,
    )
}
pub fn person(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    pause: bool,
    mode: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    pacer_workflow_orchestration::pacing::person::<crate::orchestration_ports::Owner>(
        conn, id, rev, pause, mode, now,
    )
    .map(Into::into)
}

pub use pacer_workflow_orchestration::pacing::install_mode_reader;
pub use pacer_workflow_orchestration::pacing::mode;
pub use pacer_workflow_orchestration::pacing::pause_reason;
pub use pacer_workflow_orchestration::pacing::wake_allows;
