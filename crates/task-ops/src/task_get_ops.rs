#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_read_model::task_detail::task_detail_by_id;
use pacer_store::TaskStore;
use serde_json::Value;

use super::session_ops::{SessionProbeParts, native_session_probe_parts};

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn parse_id(params: &Value) -> Result<&str, CoreError> {
    let map = params.as_object().ok_or_else(|| {
        invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(params)
        ))
    })?;
    let value = map.get("id").ok_or_else(|| invalid("id: Required"))?;
    let text = value.as_str().ok_or_else(|| {
        invalid(format!(
            "id: Invalid input: expected string, received {}",
            type_name(value)
        ))
    })?;
    if text.is_empty() {
        return Err(invalid(
            "id: Too small: expected string to have >=1 characters",
        ));
    }
    if text.encode_utf16().count() > 128 {
        return Err(invalid(
            "id: Too big: expected string to have <=128 characters",
        ));
    }
    Ok(text)
}

/// Native `task.get`: the store-only detail document (design §3.3). The
/// TypeScript enrichment (git files, retry options, tokens, the activity
/// timeline) is not composed here; `derived` marks those parts as
/// unavailable, cached or partial, and no `current_attempt` is added.
pub fn task_get_op(ctx: &Ctx, params: Value) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(task_get(ctx, params))
}

pub async fn task_get(ctx: &Ctx, params: Value) -> Result<Value, CoreError> {
    let id = parse_id(&params)?;
    let probe = native_session_probe_parts(ctx)?;
    task_get_with_probe(ctx, id, probe).await
}

async fn task_get_with_probe(
    ctx: &Ctx,
    id: &str,
    probe: SessionProbeParts,
) -> Result<Value, CoreError> {
    let ctx = ctx.clone();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || task_get_native(&ctx, &id, probe))
        .await
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
}

fn task_get_native(ctx: &Ctx, id: &str, probe: SessionProbeParts) -> Result<Value, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let omit_result_acceptance = store
        .connection()
        .map(|db| pacer_store::owner::agent_checks_pending(db, id))
        .unwrap_or(true);
    let alive_pids = probe.alive_pids;
    let alive = move |pid: i64| alive_pids.contains(&pid);
    task_detail_by_id(
        ctx,
        &probe.active,
        &mut store,
        id,
        &alive,
        omit_result_acceptance,
    )
    .map_err(|error| match error {
        pacer_read_model::Error::Store(pacer_store::StoreError::UnknownTask(_)) => {
            CoreError::new(Code::NotFound, format!("task \"{id}\" not found"))
        }
        other => CoreError::new(Code::Internal, other.to_string()),
    })
}

#[cfg(test)]
mod tests;
