#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::{RecordStopError, record_task_stop, record_task_stop_native};
use pacer_read_model::tasks::{ordinary_visibility, task_data};
use pacer_store::{TaskStore, publish};
use serde_json::{Map, Value, json};

use super::lifecycle_ops::{
    invalid, object, optional_expect_rev, project_api_task, require_string,
};

pub fn needs_task_stop_bridge(op: &str) -> bool {
    matches!(op, "task.stop")
}

pub fn task_stop_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async move {
        Err(CoreError::new(
            Code::Unavailable,
            "task stop effects bridge unavailable",
        ))
    })
}

fn publish_report(report: pacer_store::PublishReport) {
    for error in report.errors {
        eprintln!("pacer: task.stop publication failed: {error}");
    }
}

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

fn map_stop_error(ctx: &Ctx, store: &mut TaskStore, error: RecordStopError) -> CoreError {
    match error {
        RecordStopError::InvalidInput(message) => invalid(message),
        RecordStopError::UnknownTask(id) => {
            CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
        }
        RecordStopError::Conflict { message, task } => {
            let projected = if task.is_null() {
                None
            } else {
                project_api_task(ctx, store, &task).ok()
            };
            let mut err = CoreError::new(Code::Conflict, message);
            if let Some(task) = projected {
                let mut data = Map::new();
                data.insert("task".into(), task);
                err = err.data(data);
            }
            err
        }
        RecordStopError::Store(error) => CoreError::new(Code::Internal, error.to_string()),
    }
}

pub fn task_stop<'a>(
    ctx: &'a Ctx,
    params: Value,
    probe: Value,
    effects: OpFuture<'a>,
) -> OpFuture<'a> {
    Box::pin(async move {
        let p = object(&params)?;
        let id = require_task_id(p, "id")?;
        let expect_rev = optional_expect_rev(p)?;
        let runner_alive = probe
            .get("runnerAlive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut store = TaskStore::open(&ctx.pacer_home)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        let task = match record_task_stop(&mut store, &id, expect_rev, ctx.now, runner_alive) {
            Ok(task) => task,
            Err(error) => return Err(map_stop_error(ctx, &mut store, error)),
        };
        let kind = task.get("kind").and_then(Value::as_str).unwrap_or("");
        if ordinary_visibility(kind, false) != "engine-owned" {
            let event = json!({"type":"task","data": task_data(&task, &|_| false)});
            publish_report(publish(ctx, &[event]));
        }
        effects.await
    })
}

/// `task.stop` with the core off (R52): the request is recorded and the attempt's tracker, or
/// supervision when there is none, carries it out. The reply is the task summary, as TypeScript's
/// `summarizeTask`; a running task still shows `running` until its processes are confirmed gone.
pub fn task_stop_native(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = object(&params)?;
        let id = require_task_id(p, "id")?;
        let expect_rev = optional_expect_rev(p)?;
        let mut store = TaskStore::open(&ctx.pacer_home)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        let task = match takeover_stop(&mut store, &id, expect_rev, ctx.now) {
            Ok(Some(task)) => task,
            Ok(None) => {
                let recorded = match record_task_stop_native(&mut store, &id, expect_rev, ctx.now) {
                    Ok(task) => task,
                    Err(error) => return Err(map_stop_error(ctx, &mut store, error)),
                };
                // A takeover could claim between the first check and recording the
                // generic stop. Re-arbitrate before acknowledging that cancellation.
                match takeover_stop(&mut store, &id, None, ctx.now) {
                    Ok(Some(task)) => task,
                    Ok(None) => recorded,
                    Err(error) => return Err(map_stop_error(ctx, &mut store, error)),
                }
            }
            Err(error) => return Err(map_stop_error(ctx, &mut store, error)),
        };
        let kind = task.get("kind").and_then(Value::as_str).unwrap_or("");
        if ordinary_visibility(kind, false) != "engine-owned" {
            let event = json!({"type":"task","data": task_data(&task, &|_| false)});
            publish_report(publish(ctx, &[event]));
        }
        // The summary reads the stored record, which still has the attempt in flight.
        Ok(crate::task_reads::summarize_api_task(&task))
    })
}

// The source tracker may consume takeover's interrupt. Preserve user intent
// separately, including the stopped/partial transition windows, under the same
// task lock as launch, hand-back settlement and resume_turn's revision CAS.
fn takeover_stop(
    store: &mut TaskStore,
    id: &str,
    expect_rev: Option<f64>,
    now: f64,
) -> Result<Option<Value>, RecordStopError> {
    if !pacer_store::is_task_id(id) {
        return Err(RecordStopError::UnknownTask(id.into()));
    }
    store.with_task_lock(id, |locked| {
        let current = locked.read()?;
        if expect_rev.is_some_and(|rev| current["rev"].as_f64() != Some(rev)) {
            return Err(RecordStopError::Conflict {
                message: "task changed".into(),
                task: current,
            });
        }
        if current["takeover"]["native"] != true
            || !matches!(
                current["takeover"]["state"].as_str(),
                Some("starting" | "driving" | "handing_back")
            )
        {
            return Ok(None);
        }
        locked
            .update(current["rev"].as_i64().unwrap_or(0), now, |t| {
                t["takeover"]["userStop"] = json!(true);
                if t["state"] == "queued" && t["run"].is_null() {
                    t["state"] = json!("stopped");
                    t["takeover"]["state"] = json!("ended");
                    t["result"] = json!({"status":"stopped","report":"Stopped by user"});
                    if let Some(object) = t.as_object_mut() {
                        for key in ["stopPending", "resumeTurn", "harnessResume"] {
                            object.remove(key);
                        }
                    }
                    return;
                }
                t["stopPending"] = json!({"reason":"user","requestedAt":now,
                "attempt":t["run"]["attempt"],"graceMs":5000});
            })
            .map(Some)
            .map_err(RecordStopError::from)
    })
}
