#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_read_model::task_detail::task_detail_by_id;
use pacer_store::TaskStore;
use serde_json::{Value, json};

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

/// Native `task.get`: the store detail document (design §3.3) with the git files and branch,
/// the retry options, `work` and `current_attempt` composed on top (S1.18c1). Tokens and the
/// activity tail of the timeline are not composed yet (S1.18c2); `derived` says so. This door
/// has no usage broker, so `retryOptions` is `[]` and `derived.retryOptions` is `unavailable`.
pub fn task_get_op(ctx: &Ctx, params: Value) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(task_get(ctx, params))
}

pub async fn task_get(ctx: &Ctx, params: Value) -> Result<Value, CoreError> {
    task_get_with_parts(ctx, params, None).await
}

/// `task.get` with the cache-only usage-broker parts the retry options read, when the door has
/// them. A parts failure is a `policyError`, as in TypeScript's `optionsFor` catch.
pub async fn task_get_with_parts(
    ctx: &Ctx,
    params: Value,
    parts: Option<pacer_foundation::api::OpFuture<'_>>,
) -> Result<Value, CoreError> {
    let id = parse_id(&params)?;
    let probe = native_session_probe_parts(ctx)?;
    task_get_with_probe(ctx, id, probe, parts).await
}

async fn task_get_with_probe(
    ctx: &Ctx,
    id: &str,
    probe: SessionProbeParts,
    parts: Option<pacer_foundation::api::OpFuture<'_>>,
) -> Result<Value, CoreError> {
    let (ctx2, id2) = (ctx.clone(), id.to_owned());
    let blocking = tokio::task::spawn_blocking(move || task_get_native(&ctx2, &id2, probe));
    // The broker reading runs beside the git reads, as TypeScript starts both together.
    let broker = async {
        match parts {
            Some(parts) => Some(parts.await),
            None => None,
        }
    };
    let (blocking, broker) = tokio::join!(blocking, broker);
    let (mut detail, task, inputs) =
        blocking.map_err(|error| CoreError::new(Code::Internal, error.to_string()))??;
    let outcome = match (inputs, broker) {
        (Err(error), _) | (Ok(Some(_)), Some(Err(error))) => Err(error),
        (Ok(Some(selection)), Some(Ok(parts))) => {
            let (ctx2, task2) = (ctx.clone(), task.clone());
            tokio::task::spawn_blocking(move || {
                enrich::retry_options(&ctx2, &task2, parts, selection.as_ref())
            })
            .await
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
            .map(Some)
        }
        // A strategy that does not load offers no options, and says so as cached and empty.
        (Ok(None), _) => Ok(Some(json!([]))),
        (Ok(Some(_)), None) => Ok(None),
    };
    enrich::overlay_retry(&mut detail, outcome);
    Ok(detail)
}

type Inputs = Result<Option<Option<Value>>, CoreError>;

fn task_get_native(
    ctx: &Ctx,
    id: &str,
    probe: SessionProbeParts,
) -> Result<(Value, Value, Inputs), CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let omit_result_acceptance = store
        .connection()
        .map(|db| pacer_store::owner::agent_checks_pending(db, id))
        .unwrap_or(true);
    let alive_pids = probe.alive_pids;
    let alive = move |pid: i64| alive_pids.contains(&pid);
    let mut detail = task_detail_by_id(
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
    })?;
    let task = store
        .read(id)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
        .ok_or_else(|| CoreError::new(Code::NotFound, format!("task \"{id}\" not found")))?;
    enrich::overlay_task(ctx, &mut store, &mut detail, &task)?;
    let inputs = super::status_ops::retry_inputs(ctx, &task);
    Ok((detail, task, inputs))
}

mod enrich;
#[cfg(test)]
mod tests;
