//! Compatibility adapter to the extracted branch domain.
use crate::model::RunRow;
use pacer_foundation::{Ctx, api::CoreError};
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;

pub fn owner(db: &Connection, run: &RunRow) -> Result<RunRow, CoreError> {
    pacer_workflow_branch::branch::owner::<crate::branch_ports::Owner>(db, &run.into())
        .map(Into::into)
}

pub fn ensure_run_branch(ctx: &Ctx, db: &Connection, run: &RunRow) -> Result<RunRow, CoreError> {
    pacer_workflow_branch::branch::ensure_run_branch::<crate::branch_ports::Owner>(
        ctx,
        db,
        &run.into(),
    )
    .map(Into::into)
}

pub fn integration_under_lock(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
) -> Result<PathBuf, CoreError> {
    pacer_workflow_branch::branch::integration_under_lock::<crate::branch_ports::Owner>(
        ctx,
        db,
        &run.into(),
    )
}
pub fn task_run(db: &Connection, task_id: &str) -> Result<Option<RunRow>, CoreError> {
    pacer_workflow_branch::branch::task_run::<crate::branch_ports::Owner>(db, task_id)
        .map(|v| v.map(Into::into))
}
pub fn task_work_merged(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
    task: &Value,
) -> Result<bool, CoreError> {
    pacer_workflow_branch::branch::task_work_merged::<crate::branch_ports::Owner>(
        ctx,
        db,
        &run.into(),
        task,
    )
}
pub fn merge_task_under_lock(
    ctx: &Ctx,
    db: &mut Connection,
    run: &RunRow,
    task: &Value,
) -> Result<Option<String>, CoreError> {
    pacer_workflow_branch::branch::merge_task_under_lock::<crate::branch_ports::Owner>(
        ctx,
        db,
        &run.into(),
        task,
    )
}
pub fn with_task_review(
    ctx: &Ctx,
    id: &str,
    accept: bool,
    body: &mut dyn FnMut() -> Result<Value, CoreError>,
) -> Result<Value, CoreError> {
    pacer_workflow_branch::branch::with_task_review::<crate::branch_ports::Owner>(
        ctx, id, accept, body,
    )
}
pub fn sync_base(ctx: &Ctx, id: &str, rev: i64) -> Result<Value, CoreError> {
    pacer_workflow_branch::branch::sync_base::<crate::branch_ports::Owner>(ctx, id, rev)
}
pub fn assert_step_committed(ctx: &Ctx, db: &Connection, id: &str) -> Result<(), CoreError> {
    pacer_workflow_branch::branch::assert_step_committed::<crate::branch_ports::Owner>(ctx, db, id)
}
pub fn prune_abandoned(ctx: &Ctx, db: &mut Connection, of: &RunRow) -> Result<(), CoreError> {
    pacer_workflow_branch::branch::prune_abandoned::<crate::branch_ports::Owner>(
        ctx,
        db,
        &of.into(),
    )
}

pub use pacer_workflow_branch::branch::integration_path;
pub use pacer_workflow_branch::branch::run_branch_name;
pub use pacer_workflow_branch::branch::with_merge_lock;
pub use pacer_workflow_branch::branch::with_merge_lock_timeout;
