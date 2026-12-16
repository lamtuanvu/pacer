//! The parts `task.get` composes on top of the store detail: git files and branch, `work`,
//! `current_attempt` and the retry options (`taskDetailEnrichment` in `src/core/task-detail.ts`).
//! The token roll-up is `pacer_lifecycle::work_reads` (it owns the usage index and the TS
//! `rollupTokens` port); the activity tail is `pacer_store::read_activity` (S1.18c2).
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_store::TaskStore;
use pacer_task_files::{CommandGit, detail::git_summary};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

fn state(ready: bool) -> &'static str {
    if ready { "ready" } else { "unavailable" }
}

/// Git files and branch, `work` (which replaces `managedSkip`) and `current_attempt`. A work
/// table that cannot be read is an error, as TypeScript's `getWork` raises it.
pub(super) fn overlay_task(
    ctx: &Ctx,
    store: &mut TaskStore,
    detail: &mut Value,
    task: &Value,
) -> Result<(), CoreError> {
    let git = git_summary(&ctx.pacer_home, task, &CommandGit);
    detail["files"] = json!(git.files);
    detail["branch"] = json!(git.branch);
    detail["derived"]["files"] = json!(state(git.files_ready));
    detail["derived"]["branch"] = json!(state(git.branch_ready));
    if let Some(work) = work_overlay(store, task)? {
        detail["work"] = work;
        if let Some(map) = detail.as_object_mut() {
            map.remove("managedSkip");
        }
    }
    if let Some(current) = crate::task_reads::current_attempt(task) {
        detail["current_attempt"] = current;
    }
    overlay_tokens(ctx, store, detail, task)?;
    overlay_activity(ctx, detail, task)
}

/// Per-attempt `tokens` and the task's `tokens` roll-up (`attemptsWithTokens`, `rollupTokens`).
fn overlay_tokens(
    ctx: &Ctx,
    store: &mut TaskStore,
    detail: &mut Value,
    task: &Value,
) -> Result<(), CoreError> {
    let internal = |e: &dyn std::fmt::Display| CoreError::new(Code::Internal, e.to_string());
    let id = task["id"].as_str().unwrap_or_default();
    let db = store.connection().map_err(|e| internal(&e))?;
    let reads = pacer_lifecycle::work_reads::WorkReads {
        db,
        now: (ctx.now * 1000.0).floor() / 1000.0,
        pid_alive: &|_| false,
    };
    let stored = detail["attempts"].as_array().cloned().unwrap_or_default();
    let (attempts, rollup) = reads.task_tokens(id, &stored).map_err(|e| internal(&e))?;
    detail["attempts"] = Value::Array(attempts);
    detail["tokens"] = rollup;
    detail["derived"]["tokens"] = json!("ready");
    Ok(())
}

/// The review timeline's activity tail: the task's newest 500 entries within 256 KiB of the log,
/// merged by time (`readActivity` in `timelineFor`).
fn overlay_activity(ctx: &Ctx, detail: &mut Value, task: &Value) -> Result<(), CoreError> {
    let page = pacer_store::read_activity(
        ctx,
        &pacer_store::ActivityOptions {
            task_id: task["id"].as_str(),
            limit: Some(500),
            max_bytes: Some(256 * 1024),
            ..Default::default()
        },
    )
    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let Some(timeline) = detail["timeline"].as_array_mut() else {
        return Ok(());
    };
    timeline.extend(
        page.entries
            .iter()
            .map(|e| json!({"at": e["at"], "text": e["text"]})),
    );
    // A stable sort, as `Array.prototype.sort`: equal times keep store rows before the tail.
    timeline.sort_by(|a, b| {
        a["at"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&b["at"].as_f64().unwrap_or(0.0))
    });
    Ok(())
}

/// `{rootId, parentId, depth, allowDelegation?, userStarted?}` of a managed work node.
fn work_overlay(store: &mut TaskStore, task: &Value) -> Result<Option<Value>, CoreError> {
    let internal = |e: &dyn std::fmt::Display| CoreError::new(Code::Internal, e.to_string());
    let id = task["id"].as_str().unwrap_or_default();
    let db = store.connection().map_err(|e| internal(&e))?;
    let has_table = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_nodes'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(|e| internal(&e))?
        .is_some();
    if !has_table {
        return Ok(None);
    }
    let Some(node) = pacer_lifecycle::get_work(db, id).map_err(|e| internal(&e.0))? else {
        return Ok(None);
    };
    let mut work = json!({
        "rootId": node["rootId"],
        "parentId": node["parentId"],
        "depth": node["depth"],
    });
    if let Some(allow) = node
        .pointer("/options/allowDelegation")
        .filter(|v| !v.is_null())
    {
        work["allowDelegation"] = allow.clone();
    }
    let rootless = node["parentId"].as_str().is_none_or(str::is_empty);
    if rootless && task["origin"] == "human" {
        work["userStarted"] = json!(true);
    }
    Ok(Some(work))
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
