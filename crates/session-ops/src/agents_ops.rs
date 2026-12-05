//! Native `session.agent.list` / `session.agent.get`.
#![allow(clippy::result_large_err)]
use pacer_foundation::Ctx;
use pacer_foundation::api::CoreError;
use pacer_sessions::agents;
use serde_json::Value;

pub fn list(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let task = params.get("task_id").and_then(Value::as_str);
    let rows = agents::list_agent_sessions(ctx, task)?;
    Ok(Value::Array(rows))
}

pub fn get(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let task = params
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("task_id"))?;
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("id"))?;
    agents::get_agent_session(ctx, task, id)
}

fn invalid(field: &str) -> CoreError {
    CoreError::new(
        pacer_foundation::api::Code::InvalidInput,
        format!("{field}: Invalid input: expected string, received undefined"),
    )
}
