#![allow(clippy::result_large_err)]
//! The task half of the workflow engine (S6.W2): a step's task is admitted as a delegated child
//! of the run's root work node, stopped when the run ends, and named before it exists. The
//! workflow crate sits beside this one, so it reaches these through its `StepTasks` seam.
use crate::task_delegation_ops::native::{Host, admit_work};
use pacer_dispatch_ops::policy::{policy_error, policy_repo};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::{
    RecordStopError, admit::AdmitHost, read_project_strategies, record_task_stop_native,
};
use pacer_read_model::tasks::{ordinary_visibility, task_data};
use pacer_store::{TaskStore, publish};
use serde_json::{Map, Value, json};

/// Admit a step task from its `task.delegate` input: the repository resolved as `task.delegate`
/// does, the work parent and the extra record fields set at creation. Returns the record.
pub fn delegate_workflow_step(
    ctx: &Ctx,
    input: Value,
    work_parent: Option<String>,
    extra: Map<String, Value>,
) -> Result<Value, CoreError> {
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    let repo_input = input["repo"].as_str().unwrap_or_default().to_owned();
    let repo = policy_repo(ctx, &repo_input, &projects)?;
    let mut path = repo["path"].as_str().unwrap_or(&repo_input).to_owned();
    // The root work node records the run's repository as the run was started with it; the
    // admission compares the child's text with the parent's, so a step in the same checkout
    // (for example reached through a symbolic link) takes the root's spelling.
    if let Some(parent) = &work_parent
        && let Some(parent_repo) = parent_repo(ctx, parent)
        && same_dir(&parent_repo, &path)
    {
        path = parent_repo;
    }
    let mut raw = input;
    raw["repo"] = json!(path);
    // The public flat delegate shape has no commitWork flag. This trusted engine path
    // builds the full brief so the attempt prompt tells code workers to commit.
    if raw["worktree_reason"] == "workflow code step" {
        let parsed = pacer_lifecycle::parse_delegate_brief(&raw, &path)
            .map_err(|e| CoreError::new(Code::InvalidInput, e.0))?;
        raw["brief"] = parsed["brief"].clone();
        raw["brief"]["commitWork"] = json!(true);
    }
    // The engine's own children are not the caller's: no grant or role of the door applies.
    let mut env = ctx.clone();
    env.env.remove("PACER_WORK_GRANT");
    env.env.remove("PACER_ROLE");
    env.env.remove("PACER_ENFORCEMENT_TOKEN");
    let admitted = admit_work(&env, raw, path, repo, |request| {
        request.work_parent = work_parent;
        request.extra = extra;
    })?;
    Ok(admitted.task)
}

/// Stop a step task the engine no longer wants. A task that already ended is left as it is.
pub fn stop_workflow_step(ctx: &Ctx, task_id: &str) -> Result<(), CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let added = pacer_agent_sessions::held(ctx, task_id)?;
    let recorded = record_task_stop_native(&mut store, task_id, None, ctx.now);
    if !matches!(recorded, Err(RecordStopError::UnknownTask(_))) {
        pacer_agent_sessions::after_stop_blocking(ctx, task_id, added)?;
    }
    let task = match recorded {
        Ok(task) => task,
        Err(RecordStopError::Conflict { .. } | RecordStopError::UnknownTask(_)) => return Ok(()),
        Err(RecordStopError::InvalidInput(message)) => {
            return Err(CoreError::new(Code::InvalidInput, message));
        }
        Err(RecordStopError::Store(error)) => {
            return Err(CoreError::new(Code::Internal, error.to_string()));
        }
    };
    let kind = task.get("kind").and_then(Value::as_str).unwrap_or("");
    if ordinary_visibility(kind, false) != "engine-owned" {
        let event = json!({"type": "task", "data": task_data(&task, &|_| false)});
        for error in publish(ctx, &[event]).errors {
            eprintln!("pacer: workflow step stop publication failed: {error}");
        }
    }
    Ok(())
}

/// A task id as `task.delegate` makes one.
pub fn new_workflow_task_id(ctx: &Ctx) -> String {
    Host { ctx }.new_task_id(ctx.now)
}

fn parent_repo(ctx: &Ctx, parent: &str) -> Option<String> {
    let mut store = TaskStore::open(&ctx.pacer_home).ok()?;
    let task = store.read(parent).ok()??;
    task.pointer("/brief/repo")?.as_str().map(str::to_owned)
}

fn same_dir(a: &str, b: &str) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// Workflow review integration supplied by the server to keep dependencies directed down.
pub trait RunReview: Send + Sync {
    fn retry_base(&self, _ctx: &Ctx, _id: &str) -> Result<Option<String>, CoreError> {
        Ok(None)
    }
    /// Whether the task belongs to a `review: person` step, whose verdict only the person gives.
    fn person_reviewed(&self, _ctx: &Ctx, _id: &str) -> Result<bool, CoreError> {
        Ok(false)
    }
    fn adopt_retry(
        &self,
        _ctx: &Ctx,
        _db: &rusqlite::Connection,
        _id: &str,
        _next: &str,
    ) -> Result<(), CoreError> {
        Ok(())
    }
    fn review(
        &self,
        ctx: &Ctx,
        id: &str,
        accept: bool,
        body: &mut dyn FnMut() -> Result<Value, CoreError>,
    ) -> Result<Value, CoreError>;
}
static RUN_REVIEW: std::sync::OnceLock<std::sync::Arc<dyn RunReview>> = std::sync::OnceLock::new();
pub fn install_run_review(review: std::sync::Arc<dyn RunReview>) {
    let _ = RUN_REVIEW.set(review);
}
pub(crate) fn with_run_review(
    ctx: &Ctx,
    id: &str,
    accept: bool,
    body: &mut dyn FnMut() -> Result<Value, CoreError>,
) -> Result<Value, CoreError> {
    match RUN_REVIEW.get() {
        Some(hook) => hook.review(ctx, id, accept, body),
        None => body(),
    }
}

pub(crate) fn retry_base(ctx: &Ctx, id: &str) -> Result<Option<String>, CoreError> {
    match RUN_REVIEW.get() {
        Some(hook) => hook.retry_base(ctx, id),
        None => Ok(None),
    }
}
pub(crate) fn adopt_retry(
    ctx: &Ctx,
    db: &rusqlite::Connection,
    id: &str,
    next: &str,
) -> Result<(), CoreError> {
    match RUN_REVIEW.get() {
        Some(hook) => hook.adopt_retry(ctx, db, id, next),
        None => Ok(()),
    }
}

/// The refusal for a verdict on a `review: person` step's task from anyone but the person.
pub const PERSON_REVIEW_REFUSAL: &str = "Accepting, rejecting or sending back this step's work is the person's choice (the step says review: person). Agents, planners and the run's orchestrator cannot decide it; the person does, in the app or in their own terminal (pacer review <task> --accept|--reject).";

/// `assertPersonReview`: refuses a verdict on a `review: person` step's task unless the caller
/// is the person (an app session, or a local terminal outside planner, executor and
/// orchestrator sessions). Runs before anything is recorded or merged.
pub fn assert_person_review(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    let Some(hook) = RUN_REVIEW.get() else {
        return Ok(());
    };
    if !hook.person_reviewed(ctx, id)? {
        return Ok(());
    }
    let orchestrating = ctx
        .env
        .get("PACER_ROLE")
        .is_some_and(|r| r == "orchestrator")
        || ctx
            .env
            .get("PACER_RUN_GRANT")
            .is_some_and(|v| !v.is_empty());
    let person = !orchestrating
        && pacer_messaging_ops::msg_ops::participant(ctx).is_ok_and(|id| id == "human");
    if person {
        Ok(())
    } else {
        Err(CoreError::new(
            pacer_foundation::api::Code::NotAllowed,
            PERSON_REVIEW_REFUSAL,
        ))
    }
}
