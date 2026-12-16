//! Native managed dispatch: `dispatch.submit`, `dispatch.child`, `dispatch.wait`,
//! `dispatch.review`, `dispatch.retry`, `dispatch.answer` and `dispatch.stop` (`submitWork`,
//! `delegateChild`, `waitWork`, `reviewWork`, `retryWork`, `answerWork`, `stopWork` in
//! `src/core/work.ts`), answered from the Rust store with the core off.
//!
//! The caller is either a person or planner (no grant) or an executor holding a `pwg_` work grant
//! in `PACER_WORK_GRANT`; a grant reaches only its own delegated subtree.
//!
//! Seams left to other pieces (recorded in the S1.14 build report): signalling a live executor
//! on stop and supervising a wait (S1.10); the merge on an accepted review and the live-worker
//! answer (S1.11); policy re-admission on restart and the learning-evidence row of a review.
#![allow(clippy::result_large_err)]
use crate::lifecycle_ops::project_api_task;
use crate::task_delegation_ops::native::{admit_work, host_exclusions, state, summary};
use pacer_config::strategy::load_strategy;
use pacer_dispatch_ops::child_progress::child_can_progress;
use pacer_dispatch_ops::lifecycle_ops::check_params;
use pacer_dispatch_ops::policy::{policy_error, policy_repo};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::admit::WorkRequest;
use pacer_lifecycle::work_grants::{
    append_work_event, authorize_work_grant, begin_child_wait, end_child_wait, pending_children,
    require_work_scope, sync_dependent_waits,
};
use pacer_lifecycle::work_restart::{Restart, RestartRequest, restart_work};
use pacer_lifecycle::{
    AdmissionState, RecordStopError, project_selection, read_project_strategies,
    record_task_stop_native, record_work_review, task_wait_settled,
};
use pacer_store::TaskFilter;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

type Object = Map<String, Value>;

const REVIEW_LOCK_TIMEOUT: Duration = Duration::from_secs(20);

fn err(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message.into())
}

fn internal(error: impl ToString) -> CoreError {
    err(Code::Internal, error.to_string())
}

fn sha(text: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(text.as_ref()))
}

fn grant(ctx: &Ctx) -> Option<&str> {
    ctx.env
        .get("PACER_WORK_GRANT")
        .map(String::as_str)
        .filter(|g| !g.is_empty())
}

/// `authorizeWorkOperation` for the dispatch lifecycle ops: an enforcement identity only reports
/// a native child denial, and an executor without a grant has no authority.
fn caller_check(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|t| !t.is_empty())
    {
        return Err(err(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    if grant(ctx).is_none() && ctx.env.get("PACER_ROLE").map(String::as_str) == Some("executor") {
        return Err(err(Code::NotAllowed, "A scoped work grant is required"));
    }
    Ok(())
}

fn params(ctx: &Ctx, op: &str, params: &Value) -> Result<Object, CoreError> {
    caller_check(ctx)?;
    check_params(op, params)
}

fn open(ctx: &Ctx) -> Result<AdmissionState, CoreError> {
    state(ctx)
}

fn str_of<'a>(p: &'a Object, key: &str) -> &'a str {
    p.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn task_summary(ctx: &Ctx, store: &mut AdmissionState, task: &Value) -> Result<Value, CoreError> {
    let _ = (ctx, store);
    Ok(summary(task))
}

fn scoped(ctx: &Ctx, st: &mut AdmissionState, id: &str, review: bool) -> Result<(), CoreError> {
    if let Some(token) = grant(ctx) {
        let db = st.tasks.connection().map_err(internal)?;
        require_work_scope(db, token, id, review, ctx.now)?;
    }
    Ok(())
}

fn pid_alive(pid: i64) -> bool {
    #[cfg(unix)]
    {
        i32::try_from(pid)
            .is_ok_and(|p| nix::sys::signal::kill(nix::unistd::Pid::from_raw(p), None).is_ok())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// `dispatch.submit`: a managed root. A grant holder's submit is a child.
pub fn dispatch_submit(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params(ctx, "dispatch.submit", &p)?;
        if grant(ctx).is_some() {
            return child(ctx, &p);
        }
        let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
        let repo_input = str_of(&p, "repo");
        let repo = policy_repo(ctx, repo_input, &projects)?;
        let path = repo["path"].as_str().unwrap_or(repo_input).to_owned();
        if !Path::new(&path).is_dir() {
            return Err(err(
                Code::InvalidInput,
                format!("repo does not exist: {path}"),
            ));
        }
        let mut options = p.get("options").cloned().unwrap_or_else(|| json!({}));
        if !options.is_object() {
            return Err(err(Code::InvalidInput, "options: expected object"));
        }
        if let Some(kind) = p.get("kind") {
            options["kind"] = kind.clone();
        }
        let mut raw = json!({"goal": p["goal"], "repo": path, "dispatch": options});
        for key in [
            "title",
            "acceptance",
            "acceptance_timeout_min",
            "context",
            "constraints",
            "executor",
        ] {
            if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
                raw[key] = v.clone();
            }
        }
        if let Some(v) = p.get("requestId") {
            raw["request_id"] = v.clone();
        }
        if let Some(kind) = p.get("kind").and_then(Value::as_str)
            && pacer_lifecycle::TASK_KINDS.contains(&kind)
        {
            raw["kind"] = json!(kind);
        }
        let admitted = admit_work(ctx, raw, path, repo, |_| {})?;
        Ok(summary(&admitted.task))
    })
}

/// `dispatch.child`: a child of the grant holder's task.
pub fn dispatch_child(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params(ctx, "dispatch.child", &p)?;
        child(ctx, &p)
    })
}

fn git_head(dir: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", dir, "rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    let head = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success()
        && (40..=64).contains(&head.len())
        && head.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some(head)
}

fn running_in_subtree(db: &rusqlite::Connection, ancestor: &str) -> Result<usize, CoreError> {
    let mut statement = db
        .prepare(
            "WITH RECURSIVE subtree(id) AS (SELECT task_id FROM work_nodes WHERE task_id=? UNION ALL SELECT child.task_id FROM work_nodes child JOIN subtree ON child.parent_id=subtree.id) SELECT t.id, json_extract(t.record,'$.kind') FROM subtree JOIN tasks t ON t.id=subtree.id WHERE t.state='running'",
        )
        .map_err(internal)?;
    let rows = statement
        .query_map([ancestor], |r| r.get::<_, Option<String>>(1))
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    Ok(rows
        .iter()
        .filter(|kind| kind.as_deref() != Some("workflow-root"))
        .count())
}

/// What `validateProgress` reads of a child request.
struct Progress<'a> {
    caller: &'a Value,
    repo_key: &'a str,
    options: &'a Value,
    executor: Option<&'a str>,
}

/// `validateProgress` (`delegateChild`): the root and ancestor concurrency, then a permitted
/// runner with a free slot. Run before admission and again under the creation lock.
fn check_progress(
    ctx: &Ctx,
    st: &mut AdmissionState,
    progress: &Progress<'_>,
) -> Result<(), CoreError> {
    let caller = progress.caller;
    let root_id = caller["rootId"].as_str().unwrap_or_default().to_owned();
    let root = st
        .work(&root_id)
        .map_err(|e| internal(e.0))?
        .unwrap_or(Value::Null);
    if root["options"]["allowDelegation"] != true {
        return Err(err(Code::NotAllowed, "Parent cannot delegate"));
    }
    let max_root = root["options"]["maxConcurrent"].as_u64().unwrap_or(1) as usize;
    if running_in_subtree(st.tasks.connection().map_err(internal)?, &root_id)? >= max_root {
        return Err(err(
            Code::NotAllowed,
            "Child cannot make progress: root concurrency is occupied; this executor cannot suspend",
        ));
    }
    let mut ancestor = caller.clone();
    for _ in 0..64 {
        let id = ancestor["taskId"].as_str().unwrap_or_default().to_owned();
        let cap = ancestor["options"]["maxConcurrent"].as_u64().unwrap_or(1) as usize;
        if running_in_subtree(st.tasks.connection().map_err(internal)?, &id)? >= cap {
            return Err(err(
                Code::NotAllowed,
                "Child cannot make progress: ancestor concurrency is occupied; this executor cannot suspend",
            ));
        }
        let Some(next) = ancestor["parentId"].as_str().map(str::to_owned) else {
            break;
        };
        ancestor = st
            .work(&next)
            .map_err(|e| internal(e.0))?
            .ok_or_else(|| err(Code::Conflict, "Ancestor work changed"))?;
    }
    let strategy =
        load_strategy(&ctx.pacer_home).map_err(|e| err(Code::Conflict, e.to_string()))?;
    let projects = read_project_strategies(&ctx.pacer_home).map_err(|e| internal(e.0))?;
    let selection = project_selection(&strategy, progress.repo_key, &projects);
    let exclusions = host_exclusions(ctx, &strategy);
    let filter = TaskFilter {
        states: Some(&["running", "needs_input"]),
        all: true,
        ..Default::default()
    };
    let tasks = st.tasks.list(&filter).map_err(internal)?;
    child_can_progress(
        &strategy,
        selection.as_ref(),
        &exclusions,
        progress.options,
        progress.executor,
        &tasks,
        ctx.now,
    )
}

fn child(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    let token = grant(ctx)
        .ok_or_else(|| err(Code::NotAllowed, "A scoped work grant is required"))?
        .to_owned();
    let mut st = open(ctx)?;
    let (caller, parent) = {
        let db = st.tasks.connection().map_err(internal)?;
        let caller = authorize_work_grant(db, &token, ctx.now)?;
        let id = caller["taskId"].as_str().unwrap_or_default().to_owned();
        let parent = st
            .tasks
            .read(&id)
            .map_err(internal)?
            .ok_or_else(|| err(Code::UnknownTask, "Unknown work"))?;
        (caller, parent)
    };
    let caller_id = caller["taskId"].as_str().unwrap_or_default().to_owned();
    let parent_repo = parent["brief"]["repo"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if let Some(repo) = p.get("repo").and_then(Value::as_str)
        && repo != parent_repo
    {
        return Err(err(
            Code::NotAllowed,
            "Child work must use its parent's repository",
        ));
    }
    let mut merged = caller["options"].clone();
    if let Some(extra) = p.get("options").and_then(Value::as_object) {
        for (k, v) in extra {
            merged[k] = v.clone();
        }
    }
    for key in ["difficulty", "model"] {
        if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
            merged[key] = v.clone();
        }
    }
    if let Some(kind) = p.get("kind").filter(|v| !v.is_null()) {
        merged["kind"] = kind.clone();
    }
    let options = merged;
    if caller["options"]["allowDelegation"] != true {
        return Err(err(Code::NotAllowed, "This work cannot delegate children"));
    }
    load_strategy(&ctx.pacer_home).map_err(|e| err(Code::Conflict, e.to_string()))?;
    let request_id = str_of(p, "requestId").to_owned();
    let key = sha(serde_json::to_string(&request_id).map_err(internal)?);
    let fingerprint = sha(serde_json::to_string(&Value::Object(p.clone())).map_err(internal)?);
    let existing = |st: &mut AdmissionState| -> Result<Option<Value>, CoreError> {
        let db = st.tasks.connection().map_err(internal)?;
        db.execute_batch(pacer_lifecycle::WORK_REQUESTS)
            .map_err(internal)?;
        let row: Option<(String, String)> = rusqlite::OptionalExtension::optional(db.query_row(
            "SELECT fingerprint,task_id FROM work_requests WHERE scope=? AND key=?",
            rusqlite::params![caller_id, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ))
        .map_err(internal)?;
        match row {
            None => Ok(None),
            Some((fp, _)) if fp != fingerprint => Err(err(
                Code::Conflict,
                "Idempotency key was used for different child work",
            )),
            Some((_, id)) => Ok(st.tasks.read(&id).map_err(internal)?),
        }
    };
    if let Some(task) = existing(&mut st)? {
        return Ok(summary(&task));
    }
    let checkout = [
        &parent["run"]["workdir"],
        &parent["worktree"],
        &parent["result"]["worktree"],
        &parent["brief"]["repo"],
    ]
    .into_iter()
    .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
    .unwrap_or_default()
    .to_owned();
    let base = git_head(&checkout).ok_or_else(|| {
        err(
            Code::NotAllowed,
            "Cannot resolve the parent worktree commit for isolated child work",
        )
    })?;
    let progress = Progress {
        caller: &caller,
        repo_key: parent["repo"]["key"].as_str().unwrap_or_default(),
        options: &options,
        executor: p.get("executor").and_then(Value::as_str),
    };
    check_progress(ctx, &mut st, &progress)?;
    drop(st);
    let lock_name = format!(
        "work-request-{}",
        sha(format!("[\"{caller_id}\",\"{key}\"]"))
    );
    let locked = with_lock(
        ctx,
        &lock_name,
        LockOptions {
            timeout: REVIEW_LOCK_TIMEOUT,
            ..LockOptions::default()
        },
        || -> Result<Value, CoreError> {
            let mut st = open(ctx)?;
            {
                let db = st.tasks.connection().map_err(internal)?;
                authorize_work_grant(db, &token, ctx.now)?;
            }
            if let Some(task) = existing(&mut st)? {
                return Ok(summary(&task));
            }
            drop(st);
            let mut raw = json!({
                "goal": p["goal"],
                "repo": parent_repo,
                "base": base,
                "worktree_base": "head",
                "worktree": "new",
                "worktree_reason": "Isolated delegated child work",
                "dispatch": options,
            });
            for key in [
                "title",
                "acceptance",
                "acceptance_timeout_min",
                "context",
                "constraints",
                "executor",
            ] {
                if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
                    raw[key] = v.clone();
                }
            }
            if let Some(kind) = p.get("kind").and_then(Value::as_str)
                && pacer_lifecycle::TASK_KINDS.contains(&kind)
            {
                raw["kind"] = json!(kind);
            }
            let repo_ref = if parent["repo"].is_object() {
                parent["repo"].clone()
            } else {
                Value::Null
            };
            let mut env = ctx.clone();
            env.env.remove("PACER_WORK_GRANT");
            env.env.remove("PACER_ROLE");
            let admitted = admit_work(&env, raw, parent_repo.clone(), repo_ref, |request| {
                // The progress check runs again under the creation lock (TypeScript
                // `admissionValidate`): another child may have taken the slot since the first.
                request.before_create = Some(Box::new(|state| {
                    check_progress(ctx, state, &progress).map_err(|e| {
                        let text = if e.code == Code::Conflict {
                            format!("conflict: {}", e.message)
                        } else {
                            e.message
                        };
                        pacer_lifecycle::AdmissionError(text)
                    })
                }));
                request.work_parent = Some(caller_id.clone());
                request.work_request = Some(WorkRequest {
                    scope: caller_id.clone(),
                    key: key.clone(),
                    fingerprint: fingerprint.clone(),
                });
            })?;
            Ok(summary(&admitted.task))
        },
    )
    .map_err(|e| internal(e.to_string()))??;
    Ok(locked)
}

/// `dispatch.wait`: poll until the work settles or the timeout passes.
pub fn dispatch_wait(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params(ctx, "dispatch.wait", &p)?;
        let id = str_of(&p, "id").to_owned();
        let timeout = p.get("timeout_s").and_then(Value::as_f64).unwrap_or(600.0);
        let mut st = open(ctx)?;
        let mut parent = None;
        if let Some(token) = grant(ctx) {
            let db = st.tasks.connection().map_err(internal)?;
            let caller = require_work_scope(db, token, &id, false, ctx.now)?;
            let caller_id = caller["taskId"].as_str().unwrap_or_default().to_owned();
            if caller_id == id {
                return Err(err(Code::NotAllowed, "A work item cannot wait for itself"));
            }
            begin_child_wait(db, &caller_id, ctx.now)?;
            parent = Some(caller_id);
        }
        let started = std::time::Instant::now();
        let outcome = loop {
            let task = st.tasks.read(&id).map_err(internal);
            match task {
                Err(e) => break Err(e),
                Ok(None) => break Err(err(Code::UnknownTask, format!("unknown task {id}"))),
                Ok(Some(task)) => {
                    if task_wait_settled(&task, false, false) {
                        break Ok(summary(&task));
                    }
                    if started.elapsed().as_secs_f64() >= timeout {
                        break Ok(summary(&task));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        if let Some(parent) = parent {
            let now = pacer_foundation::ctx::unix_now();
            if let Ok(db) = st.tasks.connection() {
                let _ = end_child_wait(db, &parent, now);
            }
        }
        outcome
    })
}

/// `dispatch.review`: record the verdict on a settled node.
pub fn dispatch_review(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params(ctx, "dispatch.review", &p)?;
        let id = str_of(&p, "id").to_owned();
        let accepted = p.get("accepted") == Some(&json!(true));
        let note = p.get("note").and_then(Value::as_str).map(str::to_owned);
        let expect_rev = p.get("expect_rev").and_then(Value::as_f64);
        let mut st = open(ctx)?;
        let work = st
            .work(&id)
            .map_err(|e| internal(e.0))?
            .ok_or_else(|| err(Code::UnknownTask, "Unknown work"))?;
        let lock = format!(
            "work-review-{}",
            work["rootId"].as_str().unwrap_or_default()
        );
        with_lock(
            ctx,
            &lock,
            LockOptions {
                timeout: REVIEW_LOCK_TIMEOUT,
                ..LockOptions::default()
            },
            || -> Result<Value, CoreError> {
                scoped(ctx, &mut st, &id, true)?;
                let task = st
                    .tasks
                    .read(&id)
                    .map_err(internal)?
                    .ok_or_else(|| err(Code::UnknownTask, "Unknown work"))?;
                if expect_rev.is_none() || task["rev"].as_f64() != expect_rev {
                    return Err(err(
                        Code::Conflict,
                        "Work revision changed; reload before reviewing",
                    ));
                }
                if !task["review"].is_null() {
                    return Err(err(Code::Conflict, "Work was already reviewed"));
                }
                if accepted
                    && !pending_children(st.tasks.connection().map_err(internal)?, &id)?.is_empty()
                {
                    return Err(err(
                        Code::Conflict,
                        "Required children must be reviewed first",
                    ));
                }
                // The same review as `task.review`: policy, verdict, activity entry (R50).
                let request = crate::task_review_native::Request {
                    id: id.clone(),
                    verdict: if accepted { "accept" } else { "reject" },
                    note: note.clone(),
                    kind: None,
                    executor: None,
                    expect_rev,
                    expect_state: None,
                };
                crate::task_review_native::apply_policy(ctx, &request, &task)?;
                let reviewed = crate::task_review_native::record(
                    ctx,
                    &mut st.tasks,
                    &request,
                    None,
                    expect_rev.unwrap_or_default(),
                )?;
                let provenance = if grant(ctx).is_some() {
                    "requesting-agent"
                } else {
                    "human"
                };
                let db = st.tasks.connection().map_err(internal)?;
                record_work_review(db, &reviewed, &work, provenance).map_err(internal)?;
                append_work_event(
                    db,
                    &id,
                    ctx.now,
                    "work.reviewed",
                    &json!({
                        "accepted": accepted,
                        "provenance": provenance,
                        "note": note.as_deref().map(|n| n.chars().take(2000).collect::<String>()),
                    }),
                )?;
                sync_dependent_waits(db, &id, ctx.now)?;
                let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
                Ok(json!({"task": project_api_task(ctx, &mut store, &reviewed)?}))
            },
        )
        .map_err(|e| internal(e.to_string()))??;
        // Best effort, as `autoCleanTask` is.
        pacer_cleanup::auto_clean_bounded(
            ctx,
            std::slice::from_ref(&id),
            pacer_cleanup::bounded::REQUEST,
        );
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        let latest = store.read(&id).map_err(internal)?.unwrap_or(Value::Null);
        Ok(json!({"task": project_api_task(ctx, &mut store, &latest)?}))
    })
}

fn restart(ctx: &Ctx, op: &str, p: &Value, answer: bool) -> Result<Value, CoreError> {
    let p = params(ctx, op, p)?;
    let id = str_of(&p, "id").to_owned();
    let expect_rev = p
        .get("expect_rev")
        .and_then(Value::as_i64)
        .ok_or_else(|| err(Code::InvalidInput, "expect_rev: required"))?;
    let kind = if answer {
        Restart::Answer {
            text: str_of(&p, "text").to_owned(),
        }
    } else {
        Restart::Retry {
            feedback: p.get("feedback").and_then(Value::as_str).map(str::to_owned),
        }
    };
    let input = Value::Object(p.clone());
    let mut st = open(ctx)?;
    let lock = format!("work-retry-{id}");
    with_lock(ctx, &lock, LockOptions::default(), || {
        if answer {
            let live = st
                .tasks
                .read(&id)
                .map_err(internal)?
                .filter(crate::task_delegation_ops::native::live_question);
            if let Some(task) = live {
                return answer_live_work(ctx, &mut st, &p, &input, &task, expect_rev);
            }
        }
        // A replay returns the first result whatever the policy says now (`restartWork`).
        let key = sha(format!(
            "{}:{}",
            if answer { "answer" } else { "retry" },
            str_of(&p, "requestId")
        ));
        let replayed = st
            .tasks
            .connection()
            .map_err(internal)?
            .query_row(
                "SELECT 1 FROM work_retry_requests WHERE task_id=? AND key=?",
                rusqlite::params![id, key],
                |_| Ok(()),
            )
            .is_ok();
        if !replayed {
            readmit(ctx, &mut st, &id)?;
        }
        restart_work(
            &mut st.tasks,
            &id,
            &kind,
            &RestartRequest {
                request_id: str_of(&p, "requestId"),
                expect_rev,
                grant: grant(ctx),
                input: &input,
                now: ctx.now,
                executor_usable: &|executor| executor_usable(ctx, executor),
            },
            &pid_alive,
        )
        .map(|task| summary(&task))
    })
    .map_err(|e| internal(e.to_string()))?
}

/// Whether `executor` can take work now: still configured, not limited, not broken. A resume pins
/// the executor that owns its session only while this holds (M6).
fn executor_usable(ctx: &Ctx, executor: &str) -> bool {
    let Ok(strategy) = load_strategy(&ctx.pacer_home) else {
        return false;
    };
    let Some(runner) = pacer_routing::runner::resolve_runner(&strategy, executor) else {
        return false;
    };
    let ids = [Some(executor), runner["id"].as_str()];
    let marked = |file: &str, active: &dyn Fn(&Value) -> bool| {
        let marks: Map<String, Value> =
            pacer_foundation::fsutil::read_json(&ctx.pacer_home.join(file)).unwrap_or_default();
        ids.iter()
            .flatten()
            .any(|id| marks.get(*id).is_some_and(active))
    };
    let until = |v: &Value| {
        v["until"]
            .as_f64()
            .or_else(|| v.as_f64())
            .is_some_and(|u| u > ctx.now)
    };
    !marked("exhausted.json", &until) && !marked("broken.json", &until)
}

/// `dispatch.answer` for work whose attempt is waiting on its question (R48 step 1): the answer
/// reaches the running agent; no new attempt starts. The request id makes a repeat idempotent.
fn answer_live_work(
    ctx: &Ctx,
    st: &mut AdmissionState,
    p: &Object,
    input: &Value,
    task: &Value,
    expect_rev: i64,
) -> Result<Value, CoreError> {
    let id = str_of(p, "id");
    let request_id = str_of(p, "requestId");
    let valid = (1..=128).contains(&request_id.chars().count())
        && request_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !valid {
        return Err(err(
            Code::InvalidInput,
            "A stable request ID of 1–128 letters, digits, dots, dashes or underscores is required",
        ));
    }
    let text = str_of(p, "text");
    if text.is_empty() || text.encode_utf16().count() > 2000 {
        return Err(err(
            Code::InvalidInput,
            "Answer must contain 1–2000 characters",
        ));
    }
    scoped(ctx, st, id, true)?;
    let key = sha(format!("answer:{request_id}"));
    let fingerprint =
        sha(serde_json::to_string(&json!({"kind": "answer", "input": input})).map_err(internal)?);
    let db = st.tasks.connection().map_err(internal)?;
    let prior: Option<String> = db
        .query_row(
            "SELECT fingerprint FROM work_retry_requests WHERE task_id=? AND key=?",
            rusqlite::params![id, key],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(internal)?;
    if let Some(prior) = prior {
        if prior != fingerprint {
            return Err(err(
                Code::Conflict,
                "Request ID was used for different work",
            ));
        }
        return Ok(summary(task));
    }
    if task["rev"].as_i64() != Some(expect_rev) {
        return Err(err(
            Code::Conflict,
            "Work revision changed; reload before retrying",
        ));
    }
    let work = st
        .work(id)
        .map_err(|e| internal(e.0))?
        .ok_or_else(|| err(Code::UnknownTask, "Unknown managed work"))?;
    if work["options"]["expiresAt"]
        .as_f64()
        .is_some_and(|at| at <= ctx.now)
    {
        return Err(err(Code::NotAllowed, "Work deadline has expired"));
    }
    let mut tasks = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let answered =
        crate::task_delegation_ops::native::answer_live_question(ctx, &mut tasks, task, text)?;
    let db = st.tasks.connection().map_err(internal)?;
    db.execute(
        "INSERT INTO work_retry_requests(task_id,key,fingerprint,attempt) VALUES(?,?,?,?)",
        rusqlite::params![
            id,
            key,
            fingerprint,
            answered["attempts"].as_array().map_or(0, Vec::len) as i64
        ],
    )
    .map_err(internal)?;
    Ok(summary(&answered))
}

/// Policy admission and repository identity, again, before settled work runs another attempt:
/// the executor may have been excluded, the project policy changed, or the worktree moved to
/// another repository since the work was submitted (S1.14 N2).
fn readmit(ctx: &Ctx, st: &mut AdmissionState, id: &str) -> Result<(), CoreError> {
    let Some(task) = st.tasks.read(id).map_err(internal)? else {
        return Ok(());
    };
    let repo_dir = task["brief"]["repo"].as_str().unwrap_or_default();
    if repo_dir.is_empty() || !Path::new(repo_dir).is_dir() {
        return Ok(());
    }
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    let repo = policy_repo(ctx, repo_dir, &projects)?;
    if let Some(recorded) = task["repo"]["key"].as_str()
        && task["repo"].get("identityUnverified").is_none()
        && repo.get("identityUnverified").is_none()
        && repo["key"].as_str() != Some(recorded)
    {
        return Err(err(
            Code::Conflict,
            "The repository's identity changed since the work was submitted",
        ));
    }
    if let Some(tree) = task["worktree"].as_str().filter(|t| Path::new(t).exists())
        && std::fs::canonicalize(tree).ok() != std::fs::canonicalize(repo_dir).ok()
    {
        let common = |dir: &str| {
            std::process::Command::new("git")
                .args([
                    "-C",
                    dir,
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-common-dir",
                ])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| std::fs::canonicalize(String::from_utf8_lossy(&o.stdout).trim()).ok())
        };
        let (original, candidate) = (common(repo_dir), common(tree));
        if original.is_none() || original != candidate {
            return Err(err(
                Code::Conflict,
                "Task worktree no longer belongs to its repository",
            ));
        }
    }
    let executor = pacer_lifecycle::last_executor(&task);
    crate::task_delegation_ops::policy_gate(ctx)
        .apply(
            pacer_lifecycle::policy::PolicyPoint::Delegate,
            &json!({"repo": repo, "brief": task["brief"], "executor": executor,
                "retryOf": id}),
            std::time::Instant::now() + Duration::from_secs(30),
        )
        .map(|_| ())
        .map_err(|refusal| match refusal {
            pacer_lifecycle::policy::PolicyRefusal::Unavailable(message) => {
                err(Code::Unavailable, message)
            }
            pacer_lifecycle::policy::PolicyRefusal::NotAllowed { reason, .. } => {
                err(Code::NotAllowed, reason)
            }
        })
}

/// `dispatch.retry`: another attempt for settled work.
pub fn dispatch_retry(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move { restart(ctx, "dispatch.retry", &p, false) })
}

/// `dispatch.answer`: answer the work's question and run it again.
pub fn dispatch_answer(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move { restart(ctx, "dispatch.answer", &p, true) })
}

fn stop_error(error: RecordStopError) -> CoreError {
    match error {
        RecordStopError::InvalidInput(m) => err(Code::InvalidInput, m),
        RecordStopError::UnknownTask(id) => err(Code::UnknownTask, format!("unknown task {id}")),
        RecordStopError::Conflict { message, .. } => err(Code::Conflict, message),
        RecordStopError::Store(e) => internal(e),
    }
}

/// `dispatch.stop`: stop every live node of the subtree. A running node gets `stopPending`, which
/// its attempt's tracker (or supervision, when it has none) carries out (R52).
pub fn dispatch_stop(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = params(ctx, "dispatch.stop", &p)?;
        let id = str_of(&p, "id").to_owned();
        let expect_rev = p.get("expect_rev").and_then(Value::as_f64);
        let mut st = open(ctx)?;
        scoped(ctx, &mut st, &id, false)?;
        let task = st
            .tasks
            .read(&id)
            .map_err(internal)?
            .ok_or_else(|| err(Code::UnknownTask, "Unknown work"))?;
        if expect_rev.is_some() && task["rev"].as_f64() != expect_rev {
            return Err(err(Code::Conflict, "Task changed"));
        }
        let ids = {
            let db = st.tasks.connection().map_err(internal)?;
            let mut statement = db
                .prepare(
                    "WITH RECURSIVE subtree(id) AS (SELECT task_id FROM work_nodes WHERE task_id=? UNION ALL SELECT child.task_id FROM work_nodes child JOIN subtree ON child.parent_id=subtree.id) SELECT id FROM subtree",
                )
                .map_err(internal)?;
            statement
                .query_map([&id], |r| r.get::<_, String>(0))
                .map_err(internal)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(internal)?
        };
        for node in ids {
            let Some(current) = st.tasks.read(&node).map_err(internal)? else {
                continue;
            };
            if current["archived"] == true {
                continue;
            }
            let settled = matches!(
                current["state"].as_str(),
                Some("done" | "partial" | "failed" | "limit" | "stopped")
            );
            // A lane waiting on its question stays answerable unless it owns a live worker
            // (TypeScript `stopWork`: `needs_input` is stopped only when `live`).
            if settled
                || (current["state"] == "needs_input"
                    && !pacer_js_json::js_semantics::truthy(&current["live"]))
            {
                continue;
            }
            match record_task_stop_native(&mut st.tasks, &node, None, ctx.now) {
                Ok(_) => {}
                Err(RecordStopError::Conflict { .. }) => {}
                Err(e) => return Err(stop_error(e)),
            }
        }
        let task = st.tasks.read(&id).map_err(internal)?.unwrap_or(Value::Null);
        task_summary(ctx, &mut st, &task)
    })
}
