//! Compatibility adapter to the extracted orchestration domain.
use crate::deps::StepTasks;
use pacer_foundation::{Ctx, api::CoreError};
pub use pacer_workflow_orchestration::planner::{PlannerEvent, SessionChoice};
use rusqlite::Connection;
use serde_json::Value;

pub fn claim_handover(
    db: &mut Connection,
    turn: &str,
    event: &PlannerEvent,
) -> Result<bool, CoreError> {
    pacer_workflow_orchestration::planner::claim_handover::<crate::orchestration_ports::Owner>(
        db, turn, event,
    )
}
pub fn launch(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    turn: &str,
    choice: &SessionChoice,
    prompt: &str,
) -> Result<Value, CoreError> {
    pacer_workflow_orchestration::planner::launch::<crate::orchestration_ports::Owner>(
        ctx, tasks, turn, choice, prompt,
    )
}
pub fn settle(db: &mut Connection, turn: &str, status: &str, now: f64) -> Result<(), CoreError> {
    pacer_workflow_orchestration::planner::settle::<crate::orchestration_ports::Owner>(
        db, turn, status, now,
    )
}
pub fn reconcile(ctx: &Ctx, tasks: &dyn StepTasks) -> Result<(), CoreError> {
    pacer_workflow_orchestration::planner::reconcile::<crate::orchestration_ports::Owner>(
        ctx, tasks,
    )
}
pub use crate::credentials::Credentials;

pub use pacer_workflow_orchestration::planner::choose_session;
pub use pacer_workflow_orchestration::planner::resume_rejected;
pub use pacer_workflow_orchestration::planner::valid_session;
