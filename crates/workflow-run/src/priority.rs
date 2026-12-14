//! Compatibility adapter to the extracted orchestration domain.
use crate::model::RunRow;
use pacer_foundation::api::CoreError;
use rusqlite::Connection;

pub fn apply(conn: &Connection, run: &RunRow) -> Result<(), CoreError> {
    pacer_workflow_orchestration::priority::apply(conn, &run.into())
}

pub use pacer_workflow_orchestration::priority::task_priority;
