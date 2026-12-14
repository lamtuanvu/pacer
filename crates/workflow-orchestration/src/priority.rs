//! Run priority maps to queued workflow step work nodes only.
use crate::model::RunRow;

use pacer_foundation::api::CoreError;
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
pub fn task_priority(priority: &str) -> i64 {
    match priority {
        "urgent" => 100,
        "background" => -100,
        _ => 0,
    }
}
pub fn apply(conn: &Connection, run: &RunRow) -> Result<(), CoreError> {
    conn.execute("UPDATE work_nodes SET options=json_set(options,'$.priority',?) WHERE task_id IN (SELECT s.task_id FROM workflow_steps s JOIN tasks t ON t.id=s.task_id WHERE s.run_id=? AND t.state='queued' AND COALESCE(json_extract(t.record,'$.kind'),'') NOT IN ('workflow-root','orchestrate'))",params![task_priority(run.priority()),run.id]).map_err(internal)?;
    Ok(())
}
