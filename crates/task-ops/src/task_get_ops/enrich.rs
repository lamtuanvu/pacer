//! The parts `task.get` composes on top of the store detail: git files and branch, `work`,
//! `current_attempt` and the retry options (`taskDetailEnrichment` in `src/core/task-detail.ts`).
//! Tokens and the activity tail wait for S1.18c2.
use pacer_foundation::{Ctx, api::CoreError};
use pacer_store::TaskStore;
use pacer_task_files::{
    CommandGit,
    detail::{git_summary, work_overlay},
};
use serde_json::{Value, json};

fn state(ready: bool) -> &'static str {
    if ready { "ready" } else { "unavailable" }
}

/// Git files and branch, `work` (which replaces `managedSkip`) and `current_attempt`.
pub(super) fn overlay_task(ctx: &Ctx, store: &mut TaskStore, detail: &mut Value, task: &Value) {
    let git = git_summary(&ctx.pacer_home, task, &CommandGit);
    detail["files"] = json!(git.files);
    detail["branch"] = json!(git.branch);
    detail["derived"]["files"] = json!(state(git.files_ready));
    detail["derived"]["branch"] = json!(state(git.branch_ready));
    let work = store
        .connection()
        .ok()
        .and_then(|db| work_overlay(db, task));
    if let Some(work) = work {
        detail["work"] = work;
        if let Some(map) = detail.as_object_mut() {
            map.remove("managedSkip");
        }
    }
    if let Some(current) = crate::task_reads::current_attempt(task) {
        detail["current_attempt"] = current;
    }
}

/// The options for `task` from cache-only broker `parts`.
pub(super) fn retry_options(
    ctx: &Ctx,
    task: &Value,
    parts: Value,
    selection: Option<&Value>,
) -> Result<Value, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(|error| {
        CoreError::new(pacer_foundation::api::Code::Internal, error.to_string())
    })?;
    crate::status_ops::retry_options_with(ctx, &mut store, task, parts, selection)
}

/// `Ok(Some)`: composed (cached readings); `Ok(None)`: no usage broker at this door; `Err`: the
/// policy or reading failure, which TypeScript reports as `policyError` with no options.
pub(super) fn overlay_retry(detail: &mut Value, outcome: Result<Option<Value>, CoreError>) {
    match outcome {
        Ok(Some(options)) => {
            detail["retryOptions"] = options;
            detail["derived"]["retryOptions"] = json!("cached");
        }
        Ok(None) => {}
        Err(error) => {
            detail["policyError"] = json!(error.message);
            detail["derived"]["retryOptions"] = json!("cached");
        }
    }
}
