use pacer_foundation::{Ctx, api::CoreError};
use serde_json::Value;
pub struct StepDelegation {
    pub input: Value,
    pub work_parent: Option<String>,
    pub extra: serde_json::Map<String, Value>,
}

/// The task-layer calls the engine makes. `delegate` is `task.delegate` with the step's request
/// id (a replay returns the task already created), `stop` is `task.stop`, and `new_task_id`
/// names the engine-owned root work node.
pub trait StepTasks: Send + Sync {
    fn delegate(&self, ctx: &Ctx, request: StepDelegation) -> Result<Value, CoreError>;
    fn stop(&self, ctx: &Ctx, task_id: &str) -> Result<(), CoreError>;
    fn answer_question(
        &self,
        _ctx: &Ctx,
        _task: &str,
        _body: &str,
        _message: bool,
        _request: &str,
    ) -> Result<(), CoreError> {
        Err(CoreError::new(
            pacer_foundation::api::Code::Unavailable,
            "question delivery unavailable",
        ))
    }
    fn new_task_id(&self, ctx: &Ctx) -> String;
}
