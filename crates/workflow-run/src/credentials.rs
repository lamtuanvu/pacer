//! Attempt credential adapter; the run owner remains the sole grant authority.
use crate::{db, grant};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::defs::internal;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
pub struct Credentials;
impl pacer_runner::attempt::credentials::WorkflowCredentials for Credentials {
    fn ready(&self, ctx: &Ctx, task: &Value) -> Result<bool, CoreError> {
        let conn = db::open(ctx)?;
        conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_turns t JOIN workflow_runs r ON r.id = t.run_id WHERE t.task_id = ? AND t.status IN ('starting','running') AND t.deadline > ? AND r.orchestrator_task_id = t.task_id AND r.status NOT IN ('done','failed','stopped'))", params![task["id"].as_str().unwrap_or_default(), ctx.now], |r| r.get(0)).map_err(internal)
    }

    fn issue(&self, ctx: &Ctx, task: &Value) -> Result<Option<String>, CoreError> {
        let conn = db::open(ctx)?;
        let row: Option<(String, String, f64)> = conn.query_row(
            "SELECT id, run_id, deadline FROM workflow_turns WHERE task_id = ? AND status IN ('starting', 'running')",
            [task["id"].as_str().unwrap_or_default()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(internal)?;
        let Some((turn, run, deadline)) = row else {
            return Ok(None);
        };
        if db::require_run(&conn, &run)?.is_terminal() {
            return Err(grant::denied("Run has ended"));
        }
        grant::issue(&conn, &run, &turn, deadline, ctx.now).map(Some)
    }
}
