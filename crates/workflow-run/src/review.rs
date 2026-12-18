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

/// The refusal for a verdict, a stop or a skip on a `review: person` step's task from anyone but
/// the person (the same text as `assertPersonReview` and `pacer_task_ops`).
pub const PERSON_REVIEW_REFUSAL: &str = "Accepting, rejecting or sending back this step's work is the person's choice (the step says review: person). Agents, planners and the run's orchestrator cannot decide it; the person does, in the app or in their own terminal (pacer review <task> --accept|--reject).";

/// `personReviewedStep`: whether the task runs a step marked `review: person` (an agent step, or
/// a fan-out's `each` on a branch). Read-only; false when the task runs no workflow step.
pub fn person_reviewed_task(db: &Connection, task_id: &str) -> Result<bool, CoreError> {
    let Some(row) = crate::db::step_by_task(db, task_id)? else {
        return Ok(false);
    };
    person_reviewed_row(db, &row)
}

/// [`person_reviewed_task`] for a step row that is already at hand.
pub fn person_reviewed_row(db: &Connection, row: &StepRow) -> Result<bool, CoreError> {
    use pacer_workflow::schema::{ReviewBy, StepDef};
    let Some(run) = crate::db::get_run(db, &row.key.run_id)? else {
        return Ok(false);
    };
    let Some(def) = engine::load_def(db, &run)? else {
        return Ok(false);
    };
    Ok(match def.steps.get(&row.key.step_id) {
        Some(StepDef::Agent(step)) => step.review == Some(ReviewBy::Person),
        Some(StepDef::Fanout(step)) => {
            !row.key.branch.is_empty() && step.each.review == Some(ReviewBy::Person)
        }
        _ => false,
    })
}
