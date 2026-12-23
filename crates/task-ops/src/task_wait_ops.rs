#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::task_wait_settled;
use pacer_store::TaskStore;
use serde_json::{Map, Value};

use super::lifecycle_ops::{invalid, object, require_string};
use super::task_reads::summarize_api_task;

fn require_task_id(params: &Map<String, Value>, name: &str) -> Result<String, CoreError> {
    let id = require_string(params, name)?;
    let id_units = id.encode_utf16().count();
    if id.is_empty() {
        return Err(invalid(
            "id: Too small: expected string to have >=1 characters",
        ));
    }
    if id_units > 128 {
        return Err(invalid(
            "id: Too big: expected string to have <=128 characters",
        ));
    }
    Ok(id.to_owned())
}

fn optional_timeout_s(params: &Map<String, Value>) -> Result<(), CoreError> {
    match params.get("timeout_s") {
        None => Ok(()),
        Some(Value::Null) => Ok(()),
        Some(value) if !value.is_number() => Err(invalid(format!(
            "timeout_s: Invalid input: expected number, received {}",
            super::lifecycle_ops::type_name(value)
        ))),
        Some(value) => {
            let Some(n) = value.as_f64() else {
                return Err(invalid(
                    "timeout_s: Invalid input: expected int, received number",
                ));
            };
            if !n.is_finite() || n.fract() != 0.0 {
                return Err(invalid(
                    "timeout_s: Invalid input: expected int, received number",
                ));
            }
            if n < 1.0 {
                return Err(invalid("timeout_s: Too small: expected number to be >=1"));
            }
            if n > 3000.0 {
                return Err(invalid("timeout_s: Too big: expected number to be <=3000"));
            }
            Ok(())
        }
    }
}

/// `taskWait` returns: the task has ended, and so have its added agents and the checks after them.
/// Reservations that cannot be read are waited out; the caller's deadline still holds.
pub(crate) fn wait_over(ctx: &Ctx, task: &Value) -> bool {
    let id = task["id"].as_str().unwrap_or_default();
    task_wait_settled(task, false, false) && !pacer_agent_sessions::held(ctx, id).unwrap_or(true)
}

pub fn task_wait(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = object(&params)?;
        let id = require_task_id(p, "id")?;
        optional_timeout_s(p)?;
        let mut store = TaskStore::open(&ctx.pacer_home)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        let task = store
            .read(&id)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        let Some(task) = task else {
            return Err(CoreError::new(
                Code::UnknownTask,
                format!("unknown task {id}"),
            ));
        };
        if !wait_over(ctx, &task) {
            return Err(CoreError::new(
                Code::Unavailable,
                "task wait requires supervision while the task is active",
            ));
        }
        Ok(summarize_api_task(&task))
    })
}

/// `task.wait` with the core off (R53): returns the task once it has settled, or as it stands at
/// the deadline (default 600 s). The wait wakes when another connection commits (`PRAGMA
/// data_version`) and re-reads at least every two seconds; it never holds the writer.
pub fn task_wait_native(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = object(&params)?;
        let id = require_task_id(p, "id")?;
        optional_timeout_s(p)?;
        let timeout = p.get("timeout_s").and_then(Value::as_f64).unwrap_or(600.0);
        let internal = |e: &dyn ToString| CoreError::new(Code::Internal, e.to_string());
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| internal(&e))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout);
        let mut seen: Option<i64> = None;
        let mut last_read = std::time::Instant::now();
        loop {
            let version = store.connection().ok().and_then(|db| {
                db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                    .ok()
            });
            let due = seen.is_none()
                || version != seen
                || last_read.elapsed() >= std::time::Duration::from_secs(2);
            if due {
                seen = version;
                last_read = std::time::Instant::now();
                let task = store.read(&id).map_err(|e| internal(&e))?.ok_or_else(|| {
                    CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
                })?;
                if wait_over(ctx, &task) || std::time::Instant::now() >= deadline {
                    return Ok(summarize_api_task(&task));
                }
            } else if std::time::Instant::now() >= deadline {
                let task = store.read(&id).map_err(|e| internal(&e))?.ok_or_else(|| {
                    CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
                })?;
                return Ok(summarize_api_task(&task));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
}
