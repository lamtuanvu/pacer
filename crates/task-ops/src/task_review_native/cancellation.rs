//! Request cancellation checkpoints at the review write boundaries.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Owned by the async request and shared with its blocking phases. Dropping an
/// async request must signal its worker; aborting spawn_blocking alone cannot.
#[derive(Clone, Default)]
pub(crate) struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub(super) fn from_flag(flag: Arc<AtomicBool>) -> Self {
        Self(flag)
    }
    pub(crate) fn check(&self) -> Result<(), CoreError> {
        if self.0.load(Ordering::SeqCst) {
            Err(CoreError::new(Code::Unavailable, "operation cancelled"))
        } else {
            Ok(())
        }
    }
    fn check_store(&self) -> Result<(), pacer_store::StoreError> {
        self.check().map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::Interrupted, "operation cancelled").into()
        })
    }
}
pub(super) struct CancelOnDrop(Option<Cancellation>);
impl CancelOnDrop {
    pub(super) fn new(cancel: Cancellation) -> Self {
        Self(Some(cancel))
    }
    pub(super) fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(cancel) = &self.0 {
            cancel.0.store(true, Ordering::SeqCst);
        }
    }
}

/// The same verdict fields as record_review_verdict, with the cancellation
/// checkpoint *inside* the task lock and SQLite transaction, before mutation.
pub(super) fn record_cancellable(
    ctx: &Ctx,
    store: &mut TaskStore,
    request: &Request,
    executor: Option<&str>,
    rev: f64,
    cancel: &Cancellation,
) -> Result<Value, CoreError> {
    cancel.check()?;
    let result = store.update_admitted_then(&request.id, rev as i64, ctx.now, |db, task| {
        cancel.check_store()?;
        // An agent added since the first look raised the task's checks before it started.
        if pacer_store::owner::agent_checks_pending(db, &request.id) {
            return Err(pacer_store::StoreError::Admission(super::ADDED_AGENTS.into()));
        }
        if !SETTLED.contains(&task["state"].as_str().unwrap_or_default()) {
            return Err(pacer_store::StoreError::Conflict);
        }
        task["review"] = json!({"accepted": request.verdict == "accept", "kind": request.kind.as_ref().map_or_else(|| task["kind"].clone(), |k| json!(k)), "note": request.note, "at": ctx.now});
        task["resolved"] = json!("reviewed");
        Ok(())
    }, |_, _| Ok(()));
    let task = result.map_err(|error| review_error(ctx, store, error.into()))?;
    activity(ctx, &task, request.verdict, executor);
    announce(ctx, &task);
    Ok(task)
}

// Feedback-only form of lifecycle::resume_turn with a cancellable mutation.
pub(super) fn resume_feedback_cancellable(
    store: &mut TaskStore,
    id: &str,
    expect_rev: i64,
    note: &str,
    now: f64,
    cancel: &Cancellation,
) -> Result<Value, pacer_lifecycle::ResumeError> {
    let turn = &Turn::Feedback(note.to_owned());
    if !pacer_store::is_task_id(id) {
        return Err(pacer_lifecycle::ResumeError::UnknownTask(id.into()));
    }
    let task = store
        .read(id)?
        .ok_or_else(|| pacer_lifecycle::ResumeError::UnknownTask(id.into()))?;
    let conflict = |message: &str, task: Value| pacer_lifecycle::ResumeError::Conflict {
        message: message.into(),
        task,
    };
    let Some(session) = resumable_session(&task).map(str::to_owned) else {
        return Err(conflict("task has no session to resume", task));
    };
    let executor = last_executor(&task);
    let text = turn.text();
    store
        .update_admitted_named_then(
            id,
            expect_rev,
            now,
            pacer_store::Transition::ResumeTurn,
            |_, t| {
                cancel.check_store()?;
                let merged = [t["brief"]["feedback"].as_str().unwrap_or(""), note.trim()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                t["brief"]["feedback"] = json!(merged);
                if let Some(m) = t.as_object_mut() {
                    m.remove("question");
                }
                if t["worktree"].is_null()
                    && let Some(tree) = t["result"]["worktree"].clone().as_str()
                {
                    t["worktree"] = json!(tree);
                }
                if let Some(executor) = &executor {
                    t["requestedExecutor"] = json!(executor);
                }
                t["harnessResume"] = json!(session);
                t["resumeTurn"] = json!({"text": text, "kind": "feedback", "at": now});
                t["state"] = json!("queued");
                t["queue"] = json!({
                    "reason": "waiting_retry",
                    "detail": "Turn requested",
                    "since": now,
                    "position": 1,
                    "nextAt": now,
                });
                if let Some(m) = t.as_object_mut() {
                    for field in [
                        "settledAt",
                        "result",
                        "review",
                        "resolved",
                        "resolutionCheckedAt",
                        "reviewRequest",
                        "run",
                        "runnerPid",
                        "childPid",
                        "pendingAttempt",
                        "attemptStartedAt",
                        "progress",
                        "executor",
                        "backend",
                        "fallbackPending",
                        "stopPending",
                    ] {
                        m.remove(field);
                    }
                }
                Ok(())
            },
            |_, _| Ok(()),
        )
        .map_err(|error| match error {
            pacer_store::StoreError::Conflict | pacer_store::StoreError::StateChanged { .. } => {
                let current = store.read(id).ok().flatten().unwrap_or(Value::Null);
                let message = if matches!(error, pacer_store::StoreError::Conflict) {
                    "task changed"
                } else {
                    "task state changed"
                };
                conflict(message, current)
            }
            other => pacer_lifecycle::ResumeError::from(other),
        })
}
