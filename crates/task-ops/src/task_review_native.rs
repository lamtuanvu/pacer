//! `task.review` with the core off (R50, `review` in `src/core/tasks.ts`).
//!
//! The checks, the review policy hook, the verdict record with its activity entry and the
//! automatic clean follow the TypeScript order. `send_back` on work that has a harness session
//! resumes that session with the note as its first turn (R48 step 2, `Review feedback: <note>`);
//! otherwise it retries with the note as feedback. A planner's `PlannerHooks::on_review` stays a
//! no-op, and a workflow run's merge on accept is S6.
#![allow(clippy::result_large_err)]
use crate::lifecycle_ops::{invalid, object, optional_expect_rev, project_api_task};
use crate::task_delegation_ops::native::retry_with_feedback;
use crate::task_review_ops::{TASK_REVIEW_REFUSAL, is_executor_session};
use pacer_admission::{Blocker, BlockerKind, begin_work};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::policy::{PolicyPoint, PolicyRefusal};
use pacer_lifecycle::unnamed::{moved, write_unnamed};
use pacer_lifecycle::{
    RecordReviewError, TASK_KINDS, Turn, last_executor, record_review_verdict, resumable_session,
};
use pacer_read_model::tasks::{full_title, ordinary_visibility, task_data};
use pacer_store::{TaskStore, publish};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};
mod cancellation;
pub(crate) use cancellation::Cancellation;
use cancellation::{CancelOnDrop, record_cancellable, resume_feedback_cancellable};

const SETTLED: [&str; 6] = [
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];
const POLICY_DEADLINE: Duration = Duration::from_secs(30);

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

fn conflict(ctx: &Ctx, store: &mut TaskStore, message: &str, task: &Value) -> CoreError {
    let mut error = CoreError::new(Code::Conflict, message);
    if let Ok(api) = project_api_task(ctx, store, task) {
        let mut data = Map::new();
        data.insert("task".into(), api);
        error = error.data(data);
    }
    error
}

fn unknown(id: &str) -> CoreError {
    CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
}

/// What the caller asked for, checked.
pub struct Request {
    pub id: String,
    pub verdict: &'static str,
    pub note: Option<String>,
    pub kind: Option<String>,
    pub executor: Option<String>,
    pub expect_rev: Option<f64>,
    pub expect_state: Option<String>,
}

fn optional_text(p: &Map<String, Value>, name: &str) -> Result<Option<String>, CoreError> {
    match p.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid(format!(
            "{name}: Invalid input: expected string, received {}",
            crate::lifecycle_ops::type_name(&p[name])
        ))),
    }
}

/// The request as `ReviewOptions` validates it: a verdict, or the legacy `accepted` flag.
pub fn parse(params: &Value) -> Result<Request, CoreError> {
    let p = object(params)?;
    let id = optional_text(p, "id")?
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("id: Invalid input: expected string, received undefined"))?;
    let verdict = match (optional_text(p, "verdict")?.as_deref(), p.get("accepted")) {
        (Some("accept"), _) => "accept",
        (Some("reject"), _) => "reject",
        (Some("send_back"), _) => "send_back",
        (Some("retry"), _) => "retry",
        (None, Some(Value::Bool(true))) => "accept",
        (None, Some(Value::Bool(false))) => "reject",
        (Some(other), _) => {
            return Err(invalid(format!(
                "verdict: Invalid option: expected one of \"accept\"|\"reject\"|\"send_back\"|\"retry\", received \"{other}\""
            )));
        }
        (None, _) => return Err(invalid("give a verdict or accepted")),
    };
    let note = optional_text(p, "note")?;
    let executor = optional_text(p, "executor")?;
    if verdict == "send_back" && note.as_deref().is_none_or(|n| n.trim().is_empty()) {
        return Err(invalid("send_back requires a note"));
    }
    if verdict == "retry" && executor.as_deref().is_none_or(|e| e.trim().is_empty()) {
        return Err(invalid("retry requires an executor"));
    }
    let kind = optional_text(p, "kind")?;
    if let Some(kind) = &kind
        && !TASK_KINDS.contains(&kind.as_str())
    {
        return Err(invalid(format!("unknown kind \"{kind}\"")));
    }
    Ok(Request {
        id,
        verdict,
        note,
        kind,
        executor,
        expect_rev: optional_expect_rev(p)?,
        expect_state: optional_text(p, "expect_state")?,
    })
}

fn executor_of(request: &Request, task: &Value) -> Result<Option<String>, CoreError> {
    if request.verdict != "send_back" {
        return Ok(request.executor.clone());
    }
    last_executor(task)
        .map(Some)
        .ok_or_else(|| invalid("task has no executor to send back to"))
}

/// The review policy, outside every task lock (R28a).
pub(crate) fn apply_policy(ctx: &Ctx, request: &Request, task: &Value) -> Result<(), CoreError> {
    let executor = executor_of(request, task)?;
    let mut input = json!({
        "taskId": request.id, "revision": task["rev"], "state": task["state"],
        "verdict": request.verdict,
        "kind": request.kind.clone().map(Value::from).unwrap_or_else(|| task["kind"].clone()),
    });
    if let Some(note) = &request.note {
        input["note"] = json!(note);
    }
    if let Some(executor) = executor {
        input["executor"] = json!(executor);
    }
    crate::task_delegation_ops::policy_gate(ctx)
        .apply(
            PolicyPoint::Review,
            &input,
            Instant::now() + POLICY_DEADLINE,
        )
        .map(|_| ())
        .map_err(|refusal| match refusal {
            PolicyRefusal::Unavailable(message) => CoreError::new(Code::Unavailable, message),
            PolicyRefusal::NotAllowed { reason, .. } => CoreError::new(Code::NotAllowed, reason),
        })
}

fn review_error(ctx: &Ctx, store: &mut TaskStore, error: RecordReviewError) -> CoreError {
    match error {
        RecordReviewError::InvalidInput(message) => invalid(message),
        RecordReviewError::UnknownTask(id) => unknown(&id),
        RecordReviewError::Conflict { message, task } => conflict(ctx, store, &message, &task),
        RecordReviewError::Store(error) => internal(error),
    }
}

fn activity(ctx: &Ctx, task: &Value, verdict: &str, executor: Option<&str>) {
    let goal = full_title(task);
    let text = match verdict {
        "accept" => format!("Accepted \u{201c}{goal}\u{201d}"),
        "send_back" => format!(
            "Sent \u{201c}{goal}\u{201d} back to {}",
            executor.unwrap_or("its executor")
        ),
        _ => format!("Rejected \u{201c}{goal}\u{201d}"),
    };
    let repo = task["repo"]["key"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            pacer_repos::repo_key_for(
                &ctx.pacer_home,
                task["brief"]["repo"].as_str().unwrap_or_default(),
            )
        });
    let executor = task["result"]["executor"]
        .as_str()
        .or(task["executor"].as_str())
        .or(task["requestedExecutor"].as_str());
    let mut entry = json!({"kind": "verdict", "level": "info", "text": text, "repo": repo,
        "taskId": task["id"]});
    if let Some(executor) = executor {
        entry["executor"] = json!(executor);
    }
    if let Some(host) = task["run"]["host"].as_str() {
        entry["host"] = json!(host);
    }
    let _ = pacer_store::append_activity(ctx, entry);
}

fn announce(ctx: &Ctx, task: &Value) {
    let kind = task["kind"].as_str().unwrap_or("");
    if ordinary_visibility(kind, false) != "engine-owned" {
        let event = json!({"type": "task", "data": task_data(task, &|_| false)});
        for error in publish(ctx, &[event]).errors {
            eprintln!("pacer: task.review publication failed: {error}");
        }
    }
}

pub(crate) const ADDED_AGENTS: &str =
    "End this task\u{2019}s agent sessions and wait for its checks before reviewing its result";

fn no_added_agents(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    if pacer_agent_sessions::held(ctx, id)? {
        return Err(CoreError::new(Code::Conflict, ADDED_AGENTS));
    }
    Ok(())
}

/// Records the verdict on `rev` and its activity entry.
pub fn record(
    ctx: &Ctx,
    store: &mut TaskStore,
    request: &Request,
    executor: Option<&str>,
    rev: f64,
) -> Result<Value, CoreError> {
    no_added_agents(ctx, &request.id)?;
    let accepted = request.verdict == "accept";
    let task = record_review_verdict(
        store,
        &request.id,
        accepted,
        request.kind.as_deref(),
        request.note.as_deref(),
        Some(rev),
        ctx.now,
    )
    .map_err(|e| review_error(ctx, store, e))?;
    activity(ctx, &task, request.verdict, executor);
    announce(ctx, &task);
    Ok(task)
}

/// [`review`] on the blocking pool: it waits on file locks, the policy hook and the clean.
pub fn task_review_core_off(ctx: &Ctx, params: Value) -> pacer_foundation::api::OpFuture<'_> {
    task_review_core_off_cancellable(ctx, params, Default::default())
}

/// A transport can signal this flag synchronously before aborting its async call.
pub fn task_review_core_off_cancellable(
    ctx: &Ctx,
    params: Value,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move {
        let ctx = ctx.at_now();
        let cancel = Cancellation::from_flag(cancelled);
        let mut guard = CancelOnDrop::new(cancel.clone());
        let result =
            tokio::task::spawn_blocking(move || review_cancellable(&ctx, &params, &cancel)).await;
        guard.disarm();
        result.map_err(internal)?
    })
}

struct Lease(pacer_admission::WorkLease);

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.finish();
    }
}

fn lease(ctx: &Ctx) -> Result<Lease, CoreError> {
    let lease = begin_work(
        &ctx.pacer_home,
        Blocker {
            kind: BlockerKind::Operation,
            id: uuid::Uuid::new_v4().to_string(),
            label: "Reviewing task".into(),
        },
    )
    .map_err(|e| CoreError::new(Code::Conflict, e.to_string()))?;
    lease
        .claim()
        .map_err(|e| CoreError::new(Code::Conflict, e.to_string()))?;
    Ok(Lease(lease))
}

fn active_retry(store: &mut TaskStore, task: &Value) -> Result<Option<String>, CoreError> {
    let Some(prior) = task["retriedBy"].as_str() else {
        return Ok(None);
    };
    Ok(store
        .read(prior)
        .map_err(internal)?
        .filter(|p| matches!(p["state"].as_str(), Some("queued" | "running")))
        .map(|_| prior.to_owned()))
}

/// `task.review`.
pub fn review(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    review_cancellable(ctx, params, &Cancellation::default())
}

fn review_cancellable(
    ctx: &Ctx,
    params: &Value,
    cancel: &Cancellation,
) -> Result<Value, CoreError> {
    cancel.check()?;
    if is_executor_session(ctx, &std::env::current_dir().unwrap_or_default()) {
        return Err(CoreError::new(Code::NotAllowed, TASK_REVIEW_REFUSAL));
    }
    let request = parse(params)?;
    if !pacer_store::is_task_id(&request.id) {
        return Err(unknown(&request.id));
    }
    crate::workflow_step_ops::assert_person_review(ctx, &request.id)?;
    if crate::workflow_step_ops::retry_base(ctx, &request.id)?.is_some() {
        return pacer_foundation::lock::with_lock(
            ctx,
            &format!("review-{}", request.id),
            pacer_foundation::lock::LockOptions {
                timeout: Duration::from_secs(120),
                stale: Duration::from_secs(90),
            },
            || review_unlocked(ctx, params, cancel),
        )
        .map_err(|_| {
            CoreError::new(
                Code::Unavailable,
                "another review is still in progress; try again shortly",
            )
        })?;
    }
    review_unlocked(ctx, params, cancel)
}

fn review_unlocked(ctx: &Ctx, params: &Value, cancel: &Cancellation) -> Result<Value, CoreError> {
    if is_executor_session(ctx, &std::env::current_dir().unwrap_or_default()) {
        return Err(CoreError::new(Code::NotAllowed, TASK_REVIEW_REFUSAL));
    }
    let request = parse(params)?;
    let id = request.id.as_str();
    if !pacer_store::is_task_id(id) {
        return Err(unknown(id));
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let task = store
        .read(id)
        .map_err(internal)?
        .ok_or_else(|| unknown(id))?;
    if request
        .expect_rev
        .is_some_and(|rev| task["rev"].as_f64() != Some(rev))
    {
        return Err(conflict(ctx, &mut store, "task changed", &task));
    }
    let state = task["state"].as_str().unwrap_or_default();
    if !SETTLED.contains(&state)
        || request
            .expect_state
            .as_deref()
            .is_some_and(|expected| expected != state)
    {
        return Err(conflict(ctx, &mut store, "task state changed", &task));
    }
    let executor = executor_of(&request, &task)?;
    // Feedback to the same session records no verdict and may go on; anything else judges a result
    // that an added agent, or the checks after one, can still change.
    if request.verdict != "send_back" {
        no_added_agents(ctx, id)?;
    }
    cancel.check()?;
    let _lease = lease(ctx)?;
    cancel.check()?;
    apply_policy(ctx, &request, &task)?;
    // The policy may have taken a while: the task must still be what it was asked about.
    let current = store
        .read(id)
        .map_err(internal)?
        .ok_or_else(|| unknown(id))?;
    if current["rev"] != task["rev"] {
        return Err(conflict(ctx, &mut store, "task changed", &current));
    }
    cancel.check()?;
    let rev = task["rev"].as_f64().unwrap_or_default();
    match request.verdict {
        "send_back" | "retry" => {
            send_back_or_retry(ctx, &mut store, &request, &task, executor, cancel)
        }
        _ => {
            let merge = request.verdict == "accept"
                && crate::workflow_step_ops::retry_base(ctx, id)?.is_some();
            let outcome = crate::workflow_step_ops::with_run_review(
                ctx,
                id,
                request.verdict == "accept",
                &mut || {
                    // Incidental annotations during git do not undo a landed merge.
                    // A verdict, retry or state change still conflicts with this review.
                    let current = store
                        .read(id)
                        .map_err(internal)?
                        .ok_or_else(|| unknown(id))?;
                    let revision = if merge
                        && current["review"].is_null()
                        && current["retriedBy"] == task["retriedBy"]
                        && current["state"] == task["state"]
                    {
                        current["rev"].as_f64().unwrap_or(rev)
                    } else {
                        rev
                    };
                    record_cancellable(
                        ctx,
                        &mut store,
                        &request,
                        executor.as_deref(),
                        revision,
                        cancel,
                    )
                },
            )?;
            if outcome["merge"] == "conflict" {
                let mut outcome = outcome;
                let live = store
                    .read(id)
                    .map_err(internal)?
                    .ok_or_else(|| unknown(id))?;
                outcome["task"] = project_api_task(ctx, &mut store, &live)?;
                return Ok(outcome);
            }
            let reviewed = outcome;
            // Best effort, as `autoCleanTask` is.
            let (home, ids) = (ctx.clone(), vec![id.to_owned()]);
            pacer_cleanup::auto_clean_bounded(&home, &ids, pacer_cleanup::bounded::REQUEST);
            let reviewed = store.read(id).map_err(internal)?.unwrap_or(reviewed);
            Ok(json!({"task": project_api_task(ctx, &mut store, &reviewed)?}))
        }
    }
}

fn send_back_or_retry(
    ctx: &Ctx,
    store: &mut TaskStore,
    request: &Request,
    task: &Value,
    executor: Option<String>,
    cancel: &Cancellation,
) -> Result<Value, CoreError> {
    let id = request.id.as_str();
    if request.verdict == "send_back" && resumable_session(task).is_some() {
        if let Some(prior) = active_retry(store, task)? {
            return Err(CoreError::new(
                Code::Conflict,
                format!("{id} already has an active retry {prior}"),
            ));
        }
        let note = request.note.clone().unwrap_or_default();
        let rev = task["rev"].as_i64().unwrap_or_default();
        let locked = pacer_cleanup::with_clean_locks(ctx, &[id.to_owned()], || {
            cancel.check()?;
            Ok::<_, CoreError>(resume_feedback_cancellable(
                store, id, rev, &note, ctx.now, cancel,
            ))
        })
        .map_err(|e| {
            CoreError::new(
                Code::Unavailable,
                format!("could not lock {id} to resume: {e}"),
            )
        })?;
        let queued = locked?.map_err(|error| match error {
            pacer_lifecycle::ResumeError::Conflict { message, task } => {
                conflict(ctx, store, &message, &task)
            }
            pacer_lifecycle::ResumeError::UnknownTask(id) => unknown(&id),
            pacer_lifecycle::ResumeError::Store(e) => internal(e),
        })?;
        announce(ctx, &queued);
        let api = project_api_task(ctx, store, &queued)?;
        return Ok(json!({"task": api, "retry": api}));
    }
    // A work node never falls back to a retry that would drop its delegation policy.
    if pacer_lifecycle::work_node_exists(store, id) == Some(true) {
        return Err(CoreError::new(
            Code::Conflict,
            "The work could not continue its session; use dispatch.retry with feedback",
        ));
    }
    no_added_agents(ctx, id)?;
    let feedback = (request.verdict == "send_back")
        .then_some(request.note.as_deref())
        .flatten();
    cancel.check()?;
    let (retry, of) = retry_with_feedback(
        ctx,
        id,
        task["rev"].as_f64(),
        executor.as_deref(),
        feedback,
        cancel,
    )?;
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    // The new task runs: a write in between does not refuse the verdict that made it, and another
    // person's verdict stays.
    let given = of["review"].clone();
    let saved = write_unnamed(
        &mut store,
        of,
        false,
        |_| true,
        |store, of| {
            #[cfg(test)]
            crate::task_delegation_ops::tests::before_save();
            let rev = of["rev"].as_f64().unwrap_or_default();
            record(ctx, store, request, executor.as_deref(), rev).map_err(moved)
        },
    );
    let reviewed = match saved {
        Err(error) if error.code == Code::Conflict => store
            .read(id)
            .map_err(internal)?
            .filter(|now| now["review"] != given)
            .ok_or(error)?,
        saved => saved?,
    };
    let retry = store
        .read(retry["id"].as_str().unwrap_or_default())
        .map_err(internal)?
        .unwrap_or(retry);
    Ok(json!({
        "task": project_api_task(ctx, &mut store, &reviewed)?,
        "retry": project_api_task(ctx, &mut store, &retry)?,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_request_is_checked_as_review_options_are() {
        let ok = parse(&json!({"id": "t", "verdict": "accept", "kind": "docs"})).unwrap();
        assert_eq!((ok.verdict, ok.kind.as_deref()), ("accept", Some("docs")));
        let legacy = parse(&json!({"id": "t", "accepted": false})).unwrap();
        assert_eq!(legacy.verdict, "reject");
        for (params, message) in [
            (json!({"id": "t"}), "give a verdict or accepted"),
            (
                json!({"id": "t", "verdict": "send_back"}),
                "send_back requires a note",
            ),
            (
                json!({"id": "t", "verdict": "send_back", "note": "  "}),
                "send_back requires a note",
            ),
            (
                json!({"id": "t", "verdict": "retry"}),
                "retry requires an executor",
            ),
            (
                json!({"id": "t", "verdict": "accept", "kind": "nope"}),
                "unknown kind \"nope\"",
            ),
        ] {
            assert_eq!(parse(&params).err().unwrap().message, message, "{params}");
        }
    }
}

#[cfg(test)]
mod cancellation_tests;
