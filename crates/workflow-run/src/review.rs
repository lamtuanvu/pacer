//! Compatibility adapter to the extracted branch domain.
use crate::{engine, model::StepRow};
use pacer_foundation::api::CoreError;
use pacer_workflow::schema::WorkflowDef;
use rusqlite::Connection;
pub fn is_code_row(def: &WorkflowDef, row: &StepRow) -> bool {
    pacer_workflow_branch::review::is_code_row(def, &row.into())
}
pub fn is_code_task(db: &Connection, id: &str) -> Result<bool, CoreError> {
    pacer_workflow_branch::review::is_code_task::<crate::branch_ports::Owner>(db, id)
}
pub fn awaits_review(def: &WorkflowDef, row: &StepRow) -> bool {
    pacer_workflow_branch::review::awaits_review(def, &row.into())
}
pub fn needs_review(db: &Connection, def: &WorkflowDef, row: &StepRow) -> Result<bool, CoreError> {
    pacer_workflow_branch::review::needs_review::<crate::branch_ports::Owner>(db, def, &row.into())
}
pub fn settle_reviewed(
    ctx: &pacer_foundation::Ctx,
    db: &mut Connection,
) -> Result<engine::Effects, CoreError> {
    pacer_workflow_branch::review::settle_reviewed::<crate::branch_ports::Owner>(ctx, db)
}
pub fn adopt_retried_step(
    ctx: &pacer_foundation::Ctx,
    db: &Connection,
    id: &str,
    next: &str,
) -> Result<(), CoreError> {
    pacer_workflow_branch::review::adopt_retried_step::<crate::branch_ports::Owner>(
        ctx, db, id, next,
    )
}
