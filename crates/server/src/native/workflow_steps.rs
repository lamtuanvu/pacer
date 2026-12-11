//! The workflow engine's task layer in this process (S6.W2): step tasks are admitted, stopped
//! and named by the task operations, which the workflow crate cannot depend on.
use pacer_foundation::{Ctx, api::CoreError};
use pacer_task_ops::workflow_step_ops;
use pacer_workflow::run::{StepDelegation, StepTasks};
use serde_json::Value;
use std::sync::Arc;

pub(crate) struct NativeStepTasks;

impl StepTasks for NativeStepTasks {
    fn delegate(&self, ctx: &Ctx, request: StepDelegation) -> Result<Value, CoreError> {
        workflow_step_ops::delegate_workflow_step(
            ctx,
            request.input,
            request.work_parent,
            request.extra,
        )
    }
    fn stop(&self, ctx: &Ctx, task_id: &str) -> Result<(), CoreError> {
        workflow_step_ops::stop_workflow_step(ctx, task_id)
    }
    fn new_task_id(&self, ctx: &Ctx) -> String {
        workflow_step_ops::new_workflow_task_id(ctx)
    }
}

/// Installs the step layer for the run operations of this process (both doors).
pub(crate) fn install() {
    pacer_workflow::run::install_step_tasks(Arc::new(NativeStepTasks));
}
