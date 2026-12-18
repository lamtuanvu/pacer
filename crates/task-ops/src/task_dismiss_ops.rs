#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::{DismissError, dismiss_tasks};
use pacer_read_model::tasks::{full_title, ordinary_visibility, task_data};
use pacer_store::{TaskStore, append_activity, publish, read_only::workflow_involved};
use serde_json::{Map, Value, json};

use super::lifecycle_ops::{invalid, object, optional_expect_rev, project_api_task, type_name};

/// A workflow review may hold a task these operations dismiss, archive or clean. With the core on
/// only it knows which, so it takes them when a workflow could be involved; with the core off the
/// native operations check each task (`pacer_repos::review_holds`).
pub fn workflow_hold_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() {
        return false;
    }
    let ids = match op {
        "task.dismiss" => match ids_from_params(params) {
            Ok(ids) => Some(ids),
            Err(_) => return false,
        },
        "task.prune" | "host.clean" => None,
        _ => return false,
    };
    workflow_involved(&ctx.pacer_home, ids.as_deref()).unwrap_or(true)
}

pub fn ids_from_params(params: &Value) -> Result<Vec<String>, CoreError> {
    let p = object(params)?;
    let ids_value = p
        .get("ids")
        .ok_or_else(|| invalid("ids: Invalid input: expected array, received undefined"))?;
    let Some(ids_array) = ids_value.as_array() else {
        return Err(invalid(format!(
            "ids: Invalid input: expected array, received {}",
            type_name(ids_value)
        )));
    };
    let mut ids = Vec::with_capacity(ids_array.len());
    for (index, value) in ids_array.iter().enumerate() {
        let Some(id) = value.as_str() else {
            return Err(invalid(format!(
                "ids.{index}: Invalid input: expected string, received {}",
                type_name(value)
            )));
        };
        ids.push(id.to_owned());
    }
    Ok(ids)
}

fn executor_for(task: &Value) -> Option<String> {
    let attempts = task.get("attempts").and_then(Value::as_array);
    let last = attempts.and_then(|a| a.last()).unwrap_or(&Value::Null);
    for key in ["result", "executor", "requestedExecutor"] {
        if key == "result" {
            if let Some(v) = task.pointer("/result/executor").and_then(Value::as_str)
                && !v.is_empty()
            {
                return Some(v.to_owned());
            }
            continue;
        }
        if let Some(v) = task.get(key).and_then(Value::as_str)
            && !v.is_empty()
        {
            return Some(v.to_owned());
        }
        if let Some(v) = last.get(key).and_then(Value::as_str)
            && !v.is_empty()
        {
            return Some(v.to_owned());
        }
    }
    None
}

fn repo_for(task: &Value) -> Option<String> {
    task.get("repo")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            task.pointer("/brief/repo")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
}

fn map_error(ctx: &Ctx, store: &mut TaskStore, error: DismissError) -> CoreError {
    match error {
        DismissError::InvalidInput(message) => invalid(message),
        DismissError::Conflict { message, task } => {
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
        DismissError::Store(error) => CoreError::new(Code::Internal, error.to_string()),
    }
}

fn publish_report(report: pacer_store::PublishReport) {
    for error in report.errors {
        eprintln!("pacer: task.dismiss publication failed: {error}");
    }
}

pub fn task_dismiss(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = object(&params)?;
        let expect_rev = optional_expect_rev(p)?;
        let ids_value = p
            .get("ids")
            .ok_or_else(|| invalid("ids: Invalid input: expected array, received undefined"))?;
        let Some(ids_array) = ids_value.as_array() else {
            return Err(invalid(format!(
                "ids: Invalid input: expected array, received {}",
                type_name(ids_value)
            )));
        };
        if ids_array.is_empty() || ids_array.len() > 100 {
            return Err(invalid("ids: Invalid input: expected array length 1–100"));
        }
        let mut ids = Vec::with_capacity(ids_array.len());
        for (index, value) in ids_array.iter().enumerate() {
            let Some(id) = value.as_str() else {
                return Err(invalid(format!(
                    "ids.{index}: Invalid input: expected string, received {}",
                    type_name(value)
                )));
            };
            ids.push(id.to_owned());
        }
        let mut store = TaskStore::open(&ctx.pacer_home)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        // `assertDismissable`: every id first, so a held one stops the whole batch.
        for id in &ids {
            // A failed read is not "no task": the hold cannot be judged, so nothing is dismissed.
            let task = store.read(id).map_err(|error| {
                CoreError::new(
                    Code::Internal,
                    format!("cannot read {id} to check for a workflow review: {error}"),
                )
            })?;
            if let Some(task) = task
                && pacer_repos::review_holds(&ctx.pacer_home, &task).unwrap_or(true)
            {
                return Err(CoreError::new(
                    Code::NotAllowed,
                    format!(
                        "{id} cannot be dismissed: a workflow review is waiting on it. Accept, reject or send it back first."
                    ),
                ));
            }
        }
        let batch = match dismiss_tasks(&mut store, &ids, expect_rev, ctx.now) {
            Ok(batch) => batch,
            Err(error) => return Err(map_error(ctx, &mut store, error)),
        };
        let dismissed_ids: Vec<String> = batch
            .dismissed
            .iter()
            .filter_map(|t| t.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        for task in &batch.dismissed {
            let title = full_title(task);
            let mut activity = json!({
                "kind": "verdict",
                "level": "info",
                "text": format!("Dismissed “{title}”"),
                "taskId": task["id"],
            });
            if let Some(repo) = repo_for(task) {
                activity["repo"] = json!(repo);
            }
            if let Some(executor) = executor_for(task) {
                activity["executor"] = json!(executor);
            }
            if let Some(host) = task.pointer("/run/host").and_then(Value::as_str) {
                activity["host"] = json!(host);
            }
            append_activity(ctx, activity).map_err(|error| invalid(error.to_string()))?;
            let task_kind = task.get("kind").and_then(Value::as_str).unwrap_or("");
            if ordinary_visibility(task_kind, false) != "engine-owned" {
                let event = json!({"type":"task","data": task_data(task, &|_| false)});
                publish_report(publish(ctx, &[event]));
            }
        }
        // Best effort, as `autoCleanTask` is, and off when `execution.auto_clean` is false on
        // every door (FIX20). A dismissal the clean could not finish still succeeds.
        let (home_ctx, ids) = (ctx.clone(), dismissed_ids.clone());
        let _ = tokio::task::spawn_blocking(move || {
            pacer_cleanup::auto_clean_bounded(&home_ctx, &ids, pacer_cleanup::bounded::REQUEST)
        })
        .await;
        Ok(json!({
            "dismissed": dismissed_ids,
            "unknown": batch.unknown,
        }))
    })
}

#[cfg(test)]
mod forward_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_task_a_workflow_names_is_forwarded() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().join(".pacer"),
            Default::default(),
            1.0,
        );
        let forwarded =
            |id: &str| workflow_hold_stays_forwarded(&ctx, "task.dismiss", &json!({"ids": [id]}));
        assert!(!forwarded("t-step"));
        TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .connection()
            .unwrap()
            .execute_batch(
                "CREATE TABLE workflow_steps(task_id TEXT);
                 CREATE TABLE workflow_runs(conflict TEXT, status TEXT);
                 INSERT INTO workflow_steps VALUES ('t-step');
                 INSERT INTO workflow_runs VALUES ('[{\"taskId\":\"t-conflict\",\"resolutionTaskId\":\"t-record\"}]', 'waiting');",
            )
            .unwrap();
        for id in ["t-step", "t-conflict", "t-record"] {
            assert!(forwarded(id), "{id}");
        }
        assert!(!forwarded("t-other"));
        assert!(!workflow_hold_stays_forwarded(
            &ctx,
            "task.list",
            &json!({"ids": ["t-step"]})
        ));
        // Archiving and host cleanup name no task: a live run is enough.
        for (status, live) in [("done", false), ("waiting", true), ("running", true)] {
            TaskStore::open(&ctx.pacer_home)
                .unwrap()
                .connection()
                .unwrap()
                .execute("UPDATE workflow_runs SET status = ?1", [status])
                .unwrap();
            for op in ["task.prune", "host.clean"] {
                assert_eq!(
                    workflow_hold_stays_forwarded(&ctx, op, &json!({})),
                    live,
                    "{op} {status}"
                );
            }
        }
    }
}
