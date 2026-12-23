//! `restartWork` (`src/core/work.ts`): another attempt for settled managed work, for
//! `dispatch.retry` and `dispatch.answer`. One transaction under the task lock moves the task to
//! `queued` (`resume_turn`), revokes its grants and reservation, and records the request.
//!
//! Not ported: re-running policy admission (`prepareCreationAdmission`) on restart, and the
//! git common-dir check on the worktree. Both are recorded in the S1.14 build report.
#![allow(clippy::result_large_err)]
use crate::resume::{last_executor, resumable_session};
use crate::state::{get_work, read_task};
use crate::work_grants::{append_work_event, pending_work_dependencies, require_work_scope};
use pacer_foundation::api::{Code, CoreError};
use pacer_store::{StoreError, TaskStore, Transition};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::path::Path;

/// Which restart.
#[derive(Clone, Debug)]
pub enum Restart {
    Retry { feedback: Option<String> },
    Answer { text: String },
}

impl Restart {
    fn name(&self) -> &'static str {
        match self {
            Self::Retry { .. } => "retry",
            Self::Answer { .. } => "answer",
        }
    }
}

/// What the caller supplies besides the restart itself.
pub struct RestartRequest<'a> {
    pub request_id: &'a str,
    pub expect_rev: i64,
    /// The `PACER_WORK_GRANT` of a scoped caller.
    pub grant: Option<&'a str>,
    /// The request body as received, for the idempotency fingerprint.
    pub input: &'a Value,
    pub now: f64,
    /// Whether an executor can take work now: configured, not limited, not broken. A resume is
    /// pinned to its session's executor only while this holds.
    pub executor_usable: &'a dyn Fn(&str) -> bool,
}

fn err(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message.into())
}

fn internal(error: impl ToString) -> CoreError {
    err(Code::Internal, error.to_string())
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

fn request_id_ok(id: &str) -> bool {
    (1..=128).contains(&id.chars().count())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Refusals raised inside the store closure travel as `Admission("<code>\u{1}<message>")`.
fn raise(code: Code, message: &str) -> StoreError {
    StoreError::Admission(format!("{}\u{1}{message}", tag(code)))
}

fn tag(code: Code) -> &'static str {
    match code {
        Code::Conflict => "conflict",
        Code::NotAllowed => "not_allowed",
        Code::UnknownTask => "unknown_task",
        Code::InvalidInput => "invalid_input",
        Code::Unavailable => "unavailable",
        _ => "internal",
    }
}

fn untag(tag: &str) -> Code {
    match tag {
        "conflict" => Code::Conflict,
        "not_allowed" => Code::NotAllowed,
        "unknown_task" => Code::UnknownTask,
        "invalid_input" => Code::InvalidInput,
        "unavailable" => Code::Unavailable,
        _ => Code::Internal,
    }
}

fn lift(error: CoreError) -> StoreError {
    raise(error.code, &error.message)
}

fn lower(error: StoreError) -> CoreError {
    match error {
        StoreError::Admission(text) => match text.split_once('\u{1}') {
            Some((code, message)) => err(untag(code), message),
            None => err(Code::Internal, text),
        },
        StoreError::Conflict => err(
            Code::Conflict,
            "Work revision changed; reload before retrying",
        ),
        StoreError::StateChanged { .. } => {
            err(Code::Conflict, "Work is not eligible for another attempt")
        }
        StoreError::UnknownTask(_) => err(Code::UnknownTask, "Unknown managed work"),
        other => internal(other),
    }
}

/// `userStartedRetry` (`src/api/ops.ts`): the `dispatch.retry` params of a `task.retry` on a root
/// a person started, which restarts in place and keeps its work node, so its policy. The request
/// id is stable per revision, so a repeated click retries once. `refusal` answers for any other
/// managed work: a child or a planner's root is restarted through `dispatch.*` only.
pub fn task_retry_params(
    task: &Value,
    work: &Value,
    expect_rev: Option<i64>,
    executor: Option<&str>,
    refusal: &str,
) -> Result<Value, CoreError> {
    if !work["parentId"].is_null() || task["origin"] != "human" {
        return Err(err(Code::NotAllowed, refusal));
    }
    if executor.is_some_and(|e| !e.is_empty()) {
        return Err(err(
            Code::InvalidInput,
            "Executor overrides are not yet supported for managed retry",
        ));
    }
    let id = task["id"].as_str().unwrap_or_default();
    let rev = expect_rev.or(task["rev"].as_i64()).unwrap_or_default();
    Ok(json!({"id": id, "expect_rev": rev, "requestId": format!("retry-{id}-{rev}")}))
}

/// Whether `task.answer` can continue managed work (`canContinue`): its attempt is waiting on the
/// question now, or it recorded a session. The refusal names `dispatch.answer`, which clients
/// look for (`dispatchRefusal`, `packages/view-model/src/managed-root.ts`).
pub fn task_answer_continues(task: &Value, live: bool) -> Result<(), CoreError> {
    let session = task["harnessSession"]
        .as_str()
        .is_some_and(|s| !s.is_empty());
    if task["interactionMode"] != "conversation" && (live || session) {
        return Ok(());
    }
    Err(err(
        Code::NotAllowed,
        "Use dispatch.answer with a requestId and revision for managed work",
    ))
}

/// The `dispatch.answer` params that continue settled managed work on its session, pinned to the
/// executor that owns it. Without that executor the client answers through `dispatch.answer`,
/// which starts the work again from its brief.
pub fn task_answer_params(
    task: &Value,
    text: &str,
    executor_usable: &dyn Fn(&str) -> bool,
) -> Result<Value, CoreError> {
    if task["state"] != "needs_input"
        || !task["question"].is_object()
        || !task["question"]["answer"].is_null()
        || !task["retriedBy"].is_null()
    {
        return Err(err(Code::Conflict, "task is not waiting for an answer"));
    }
    if resumable_session(task).is_none()
        || !last_executor(task).is_some_and(|e| executor_usable(&e))
    {
        return Err(err(
            Code::Conflict,
            "The work could not continue its session; use dispatch.answer with a requestId and revision",
        ));
    }
    let id = task["id"].as_str().unwrap_or_default();
    let rev = task["rev"].as_i64().unwrap_or_default();
    Ok(
        json!({"id": id, "expect_rev": rev, "requestId": format!("answer-{id}-{rev}"), "text": text}),
    )
}

fn attempts(task: &Value) -> usize {
    task["attempts"].as_array().map_or(0, Vec::len)
}

fn pid(task: &Value, key: &str) -> Option<i64> {
    task[key].as_i64().filter(|p| *p > 0)
}

fn git_head(worktree: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", worktree, "rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    let head = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(head)
}

/// Restart `id`. Returns the queued task. `pid_alive` tells whether a recorded pid is running.
pub fn restart_work(
    store: &mut TaskStore,
    id: &str,
    restart: &Restart,
    request: &RestartRequest<'_>,
    pid_alive: &dyn Fn(i64) -> bool,
) -> Result<Value, CoreError> {
    let kind = restart.name();
    let now = request.now;
    let usable = request.executor_usable;
    if !request_id_ok(request.request_id) {
        return Err(err(
            Code::InvalidInput,
            "A stable request ID of 1–128 letters, digits, dots, dashes or underscores is required",
        ));
    }
    match restart {
        Restart::Answer { text } if text.is_empty() || text.encode_utf16().count() > 2000 => {
            return Err(err(
                Code::InvalidInput,
                "Answer must contain 1–2000 characters",
            ));
        }
        Restart::Retry { feedback: Some(f) } if f.encode_utf16().count() > 2000 => {
            return Err(err(
                Code::InvalidInput,
                "Feedback must contain at most 2000 characters",
            ));
        }
        _ => {}
    }
    let key = hex(format!("{kind}:{}", request.request_id));
    let fingerprint = hex(
        serde_json::to_string(&json!({"kind": kind, "input": request.input})).map_err(internal)?,
    );
    let db = store.connection().map_err(internal)?;
    if let Some(grant) = request.grant {
        require_work_scope(db, grant, id, true, now)?;
    }
    let prior: Option<String> = db
        .query_row(
            "SELECT fingerprint FROM work_retry_requests WHERE task_id=? AND key=?",
            params![id, key],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let replay = |db: &Connection, prior: String| -> Result<Value, CoreError> {
        if prior != fingerprint {
            return Err(err(
                Code::Conflict,
                "Request ID was used for different work",
            ));
        }
        read_task(db, id)
            .map_err(|e| internal(e.0))?
            .ok_or_else(|| err(Code::UnknownTask, "Unknown managed work"))
    };
    if let Some(prior) = prior {
        return replay(db, prior);
    }
    let before = read_task(db, id).map_err(|e| internal(e.0))?;
    let work = get_work(db, id).map_err(|e| internal(e.0))?;
    let (Some(before), Some(_)) = (before, work) else {
        return Err(err(Code::UnknownTask, "Unknown managed work"));
    };
    if matches!(restart, Restart::Answer { .. }) && before["live"].as_bool() == Some(true) {
        return Err(err(
            Code::Unavailable,
            "Answering live work is not available in this build yet",
        ));
    }
    let worktree = before["worktree"]
        .as_str()
        .or_else(|| before["result"]["worktree"].as_str())
        .map(str::to_owned);
    if let Some(tree) = before["worktree"].as_str()
        && !Path::new(tree).exists()
    {
        return Err(err(
            Code::Conflict,
            "Task worktree is unavailable; restore it before retrying",
        ));
    }
    let mut answer_base = None;
    if matches!(restart, Restart::Answer { .. })
        && let Some(tree) = &worktree
    {
        if !Path::new(tree).exists() {
            return Err(err(Code::Conflict, "Worktree is unavailable for answering"));
        }
        answer_base = Some(git_head(tree).ok_or_else(|| {
            err(
                Code::InvalidInput,
                "Cannot read the asking executor's worktree HEAD",
            )
        })?);
    }
    let old = RefCell::new(Value::Null);
    let created = RefCell::new(false);
    // The transition is named: stopped work is revived only by the owner's
    // `owner_restart`; a state change under us fails the named check.
    let transition = if before["state"] == "stopped" {
        Transition::OwnerRestart
    } else {
        Transition::ResumeTurn
    };
    let written = store
        .update_admitted_named_then(
            id,
            request.expect_rev,
            now,
            transition,
            |db, task| {
                if let Some(grant) = request.grant {
                    require_work_scope(db, grant, id, true, now).map_err(lift)?;
                }
                if let Some(existing) = db
                    .query_row(
                        "SELECT fingerprint FROM work_retry_requests WHERE task_id=? AND key=?",
                        params![id, key],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                {
                    if existing != fingerprint {
                        return Err(raise(Code::Conflict, "Request ID was used for different work"));
                    }
                    return Err(StoreError::Unchanged);
                }
                let current = get_work(db, id)
                    .map_err(|e| StoreError::Admission(e.0))?
                    .ok_or_else(|| raise(Code::UnknownTask, "Unknown managed work"))?;
                let state = task["state"].as_str().unwrap_or_default().to_owned();
                let review_accepted = &task["review"]["accepted"];
                let accepted = !matches!(review_accepted, Value::Null | Value::Bool(false));
                if task["archived"].as_bool() == Some(true)
                    || !["failed", "partial", "limit", "needs_input", "stopped", "done"]
                        .contains(&state.as_str())
                    || accepted
                    || (state == "done" && *review_accepted != Value::Bool(false))
                {
                    return Err(raise(Code::Conflict, "Work is not eligible for another attempt"));
                }
                if state == "stopped" && request.grant.is_some() {
                    return Err(raise(Code::NotAllowed, "Only the owner may restart stopped work"));
                }
                if pid(task, "runnerPid").is_some_and(pid_alive) || pid(task, "childPid").is_some_and(pid_alive) {
                    return Err(raise(Code::Conflict, "Previous executor is still active"));
                }
                if let Some(tree) = task["worktree"].as_str()
                    && !Path::new(tree).exists()
                {
                    return Err(raise(
                        Code::Conflict,
                        "Task worktree is unavailable; restore it before retrying",
                    ));
                }
                if let Some(at) = current["options"]["expiresAt"].as_f64()
                    && at <= now
                {
                    return Err(raise(Code::NotAllowed, "Work deadline has expired"));
                }
                let max = current["options"]["maxAttempts"].as_u64().unwrap_or(3) as usize;
                if attempts(task) >= max {
                    return Err(raise(Code::NotAllowed, "Managed work attempt limit reached"));
                }
                if !pending_work_dependencies(db, id)
                    .map_err(lift)?
                    .is_empty()
                {
                    return Err(raise(Code::Conflict, "Required dependencies have not been reviewed"));
                }
                let mut ancestor = current["parentId"].as_str().map(str::to_owned);
                let mut hops = 0;
                while let Some(parent) = ancestor {
                    hops += 1;
                    if hops > 64 {
                        break;
                    }
                    if read_task(db, &parent)
                        .map_err(|e| StoreError::Admission(e.0))?
                        .is_some_and(|t| t["state"] == "stopped")
                    {
                        return Err(raise(
                            Code::NotAllowed,
                            "A stopped ancestor cannot resume child work",
                        ));
                    }
                    ancestor = get_work(db, &parent)
                        .map_err(|e| StoreError::Admission(e.0))?
                        .and_then(|n| n["parentId"].as_str().map(str::to_owned));
                }
                if matches!(restart, Restart::Answer { .. })
                    && (state != "needs_input"
                        || task["question"].is_null()
                        || !task["question"]["answer"].is_null())
                {
                    return Err(raise(Code::Conflict, "Work is not waiting for an answer"));
                }
                *old.borrow_mut() = json!({
                    "state": task["state"],
                    "result": task["result"]["status"],
                    "review": task["review"],
                    "attempts": attempts(task),
                });
                match restart {
                    Restart::Answer { text } => {
                        let question = task["question"]["text"].clone();
                        let mut qa = task["brief"]["qa"].as_array().cloned().unwrap_or_default();
                        qa.push(json!({"q": question, "a": text}));
                        task["brief"]["qa"] = Value::Array(qa);
                        if let Some(base) = &answer_base {
                            task["brief"]["base"] = json!(base);
                        }
                        let executor = [
                            &task["result"]["executor"],
                            &task["executor"],
                            &task["attempts"]
                                .as_array()
                                .and_then(|a| a.last())
                                .map_or(Value::Null, |a| a["executor"].clone()),
                            &task["requestedExecutor"],
                        ]
                        .into_iter()
                        .find(|v| !v.is_null())
                        .cloned()
                        .unwrap_or(Value::Null);
                        task["requestedExecutor"] = executor;
                    }
                    Restart::Retry { feedback } => {
                        if let Some(extra) = feedback.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
                            let merged = [task["brief"]["feedback"].as_str().unwrap_or(""), extra]
                                .into_iter()
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n\n");
                            task["brief"]["feedback"] = json!(merged);
                        }
                    }
                }
                if task["worktree"].is_null()
                    && let Some(tree) = task["result"]["worktree"].clone().as_str()
                {
                    task["worktree"] = json!(tree);
                }
                // R48 step 2 (M6): work that recorded a harness session resumes it with the
                // turn, on the executor that owns the session. A retry with nothing to say
                // starts afresh, as before.
                let turn = match restart {
                    Restart::Answer { text } => Some(("answer", text.clone())),
                    Restart::Retry { feedback } => feedback
                        .as_deref()
                        .map(str::trim)
                        .filter(|f| !f.is_empty())
                        .map(|f| ("feedback", format!("Review feedback: {f}"))),
                };
                // The session belongs to the executor that ran it, so the resume pins that
                // executor, and only while it can take work; otherwise the work routes anew
                // from the brief, which carries the turn, as TS did. `restartResume` lets one
                // refused resume fall back to a fresh attempt (settle), never a second one.
                if let (Some(session), Some((kind, text))) =
                    (resumable_session(task).map(str::to_owned), turn)
                    && let Some(executor) = last_executor(task).filter(|e| (usable)(e))
                {
                    task["requestedExecutor"] = json!(executor);
                    task["harnessResume"] = json!(session);
                    task["restartResume"] = json!(true);
                    task["resumeTurn"] = json!({"text": text, "kind": kind, "at": now});
                }
                task["state"] = json!("queued");
                task["queue"] = json!({
                    "reason": "waiting_retry",
                    "detail": "Restart requested",
                    "since": now,
                    "position": 1,
                    "nextAt": now,
                });
                if let Some(object) = task.as_object_mut() {
                    for field in [
                        "settledAt", "result", "review", "resolved", "resolutionCheckedAt", "question",
                        "reviewRequest", "run", "runnerPid", "childPid", "pendingAttempt",
                        "attemptStartedAt", "progress", "executor", "backend", "fallbackPending",
                    ] {
                        object.remove(field);
                    }
                }
                *created.borrow_mut() = true;
                Ok(())
            },
            |db, next| {
                let before_attempts = old.borrow()["attempts"].as_i64().unwrap_or(0);
                db.execute("UPDATE work_grants SET revoked=1 WHERE task_id=?", [id])?;
                db.execute("DELETE FROM work_reservations WHERE task_id=?", [id])?;
                db.execute(
                    "INSERT INTO work_retry_requests(task_id,key,fingerprint,attempt) VALUES(?,?,?,?)",
                    params![id, key, fingerprint, before_attempts + 1],
                )?;
                append_work_event(
                    db,
                    id,
                    now,
                    if kind == "answer" { "work.answer_recorded" } else { "work.retry_requested" },
                    &json!({"attempt": before_attempts + 1, "previous": *old.borrow(), "requestIdHash": key}),
                )
                .map_err(lift)?;
                let _ = next;
                Ok(())
            },
        );
    match written {
        Ok(task) => Ok(task),
        Err(StoreError::Unchanged) if !*created.borrow() => {
            let db = store.connection().map_err(internal)?;
            let prior: String = db
                .query_row(
                    "SELECT fingerprint FROM work_retry_requests WHERE task_id=? AND key=?",
                    params![id, key],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            replay(db, prior)
        }
        Err(other) => Err(lower(other)),
    }
}
