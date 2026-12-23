//! The native half of the delegation ops (S1.8): `task.delegate`, `task.retry`,
//! `task.retry_all`, `task.answer` and `task.ask` answered from the Rust store, with the core
//! off. They share one admission (`pacer_lifecycle::admit`); this file is its host: config,
//! repositories, pause, ids and the policy snapshot.
//!
//! What stays outside until a later piece: the drain that starts a queued task (S1.9a), a
//! live-worker answer and `task.send` (S1.11), managed-dispatch roots (S1.14).
use crate::dispatch_work_ops::{executor_usable, restart};
use crate::lifecycle_ops::project_api_task as project;
use pacer_config::strategy::load_strategy;
use pacer_dispatch_ops::policy::{policy_error, policy_repo};
use pacer_engine::pause::read_pause;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_interactive::answer::{Refused::NotWaiting, input_available};
use pacer_lifecycle::{
    AdmissionError, AdmissionState,
    admit::{AdmitError, AdmitHost, Admitted, DelegateRequest, admit, difficulty_warning},
    policy::PolicyGate,
    read_project_strategies,
    unnamed::{Refused, moved, same_question, write_unnamed},
    work_restart,
};
use pacer_store::TaskStore;
use serde_json::{Map, Value, json};

type Object = Map<String, Value>;

pub(crate) struct Host<'a> {
    pub ctx: &'a Ctx,
}

/// The host's runner exclusions (runner id to reason) for a strategy.
pub(crate) fn host_exclusions(ctx: &Ctx, strategy: &Value) -> Value {
    Host { ctx }.exclusions(strategy)
}

const BUILT_IN_AGENTS: &[&str] = &["claude-code", "codex", "cursor", "grok", "agy", "opencode"];

impl AdmitHost for Host<'_> {
    fn strategy(&self) -> Result<Value, AdmissionError> {
        load_strategy(&self.ctx.pacer_home).map_err(|e| AdmissionError(e.to_string()))
    }
    fn projects(&self) -> Result<Value, AdmissionError> {
        read_project_strategies(&self.ctx.pacer_home)
    }
    fn registered(&self, path: &str) -> Option<Value> {
        pacer_repos::registered_repo(&self.ctx.pacer_home, path)
    }
    /// S1 has the local host and the built-in drivers only (R23, R28a); routing (S1.6) owns the rest.
    fn exclusions(&self, strategy: &Value) -> Value {
        let mut out = Map::new();
        for (id, runner) in strategy["runners"].as_object().into_iter().flatten() {
            let account = runner["account"].as_str().unwrap_or("");
            let reason = if runner["host"].as_str().is_some_and(|h| !h.is_empty()) {
                Some("remote hosts not available")
            } else if !BUILT_IN_AGENTS.contains(&runner["agent"].as_str().unwrap_or("")) {
                Some("executor plugin not available in this build")
            } else if strategy["accounts"][account]["source"] == "orca" {
                Some("orca backend not available in this build")
            } else {
                None
            };
            if let Some(reason) = reason {
                out.insert(id.clone(), json!(reason));
            }
        }
        Value::Object(out)
    }
    fn paused(&self) -> bool {
        read_pause(self.ctx).is_some()
    }
    fn policy(&self) -> PolicyGate {
        policy_gate(self.ctx)
    }
    fn new_task_id(&self, now: f64) -> String {
        let mut suffix = [0u8; 2];
        rand::fill(&mut suffix);
        format!(
            "t-{}-{:02x}{:02x}",
            local_stamp(now as i64),
            suffix[0],
            suffix[1]
        )
    }
    fn machine_id(&self) -> Option<String> {
        pacer_foundation::fsutil::read_json::<Value>(
            &self.ctx.pacer_home.join("identity/machine.json"),
        )?
        .get("publicId")?
        .as_str()
        .map(str::to_owned)
    }
    fn default_title(&self, goal: &str) -> String {
        pacer_read_model::tasks::goal_title(goal, true)
    }
    /// `strictCandidateSkip` (the judgement lives in `pacer_dispatch_ops::strict_skip`).
    fn strict_candidate_skip(
        &self,
        strategy: &Value,
        input: &Value,
        projects: &Value,
        repo: &Value,
        now: f64,
    ) -> Option<Value> {
        pacer_dispatch_ops::strict_skip::strict_candidate_skip(
            self.ctx, strategy, input, projects, repo, now,
        )
    }
}

/// Shared provider-consulting policy gate for delegation and drain routing (the gate itself
/// lives in `pacer-lifecycle`, so message turns ask the same plugins).
pub fn policy_gate(ctx: &Ctx) -> PolicyGate {
    pacer_lifecycle::policy::gate(ctx)
}

/// `YYYYMMDD-HHMMSS` of `now` in local wall-clock time, as `newTaskId`.
fn local_stamp(now: i64) -> String {
    let (flag, arg) = if cfg!(target_os = "macos") {
        ("-r", now.to_string())
    } else {
        ("-d", format!("@{now}"))
    };
    std::process::Command::new("/bin/date")
        .args([flag, &arg, "+%Y%m%d-%H%M%S"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() == 15 && s.as_bytes()[8] == b'-')
        .unwrap_or_else(|| "19700101-000000".into())
}

pub(crate) fn core_error(error: AdmitError) -> CoreError {
    let (code, message, hint) = match error {
        AdmitError::Invalid { message, hint } => (Code::InvalidInput, message, hint),
        AdmitError::Conflict { message, hint } => (Code::Conflict, message, hint),
        AdmitError::NotAllowed { message, hint } => (Code::NotAllowed, message, hint),
        AdmitError::Unavailable(message) => (Code::Unavailable, message, None),
        AdmitError::Internal(message) => (Code::Internal, message, None),
    };
    let error = CoreError::new(code, message);
    match hint {
        Some(hint) => error.hint(hint),
        None => error,
    }
}

fn store_error(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// `summarizeTask`: the API task summary, with the difficulty fields leading.
pub(crate) fn summary(task: &Value) -> Value {
    let mut out = Map::new();
    if task["difficultySource"].is_string() {
        for key in ["difficulty", "difficultySource", "model"] {
            if let Some(value) = task.get(key).filter(|v| !v.is_null()) {
                out.insert(key.into(), value.clone());
            }
        }
    }
    if let Value::Object(rest) = crate::task_reads::summarize_api_task(task) {
        out.extend(rest);
    }
    Value::Object(out)
}

pub(crate) fn state(ctx: &Ctx) -> Result<AdmissionState, CoreError> {
    AdmissionState::open(&ctx.pacer_home).map_err(|e| store_error(e.0))
}

/// Admit one request built by a caller with its own checks (managed dispatch). `configure` sets
/// the request's work parent, work request and placement.
pub(crate) fn admit_work<'a>(
    ctx: &Ctx,
    raw: Value,
    default_repo: String,
    repo_ref: Value,
    configure: impl FnOnce(&mut DelegateRequest<'a>),
) -> Result<Admitted, CoreError> {
    let host = Host { ctx };
    let mut request = DelegateRequest::new(raw, default_repo);
    request.repo_ref = Some(repo_ref);
    request.source = Some("planner".into());
    configure(&mut request);
    let mut store = state(ctx)?;
    admit(ctx, &mut store, &host, request).map_err(core_error)
}

pub(super) fn delegate(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    delegate_with_source(ctx, p, None)
}

pub(super) fn delegate_with_source(
    ctx: &Ctx,
    p: &Object,
    source: Option<&str>,
) -> Result<Value, CoreError> {
    let host = Host { ctx };
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    let repo_input = p["repo"].as_str().unwrap_or_default();
    let repo = policy_repo(ctx, repo_input, &projects)?;
    let path = repo["path"].as_str().unwrap_or(repo_input).to_owned();
    let mut raw = Value::Object(p.clone());
    raw["repo"] = json!(path);
    raw.as_object_mut().map(|m| m.remove("force"));
    let mut request = DelegateRequest::new(raw, path);
    request.repo_ref = Some(repo);
    request.source = Some(
        source
            .or_else(|| p.get("source").and_then(Value::as_str))
            .unwrap_or("planner")
            .into(),
    );
    request.force = p.get("force") == Some(&json!(true));
    // `origin = input.origin ?? callerParticipant(ctx).id`: the caller reads the run-end report
    // and may message the task as its parent.
    request.origin = pacer_messaging_ops::msg_ops::participant(ctx).ok();
    let mut store = state(ctx)?;
    let admitted = admit(ctx, &mut store, &host, request).map_err(core_error)?;
    Ok(result(admitted))
}

fn result(admitted: Admitted) -> Value {
    let mut out = summary(&admitted.task);
    let mut warnings = admitted.warnings;
    if warnings.is_empty() && admitted.task["difficultySource"] == "unspecified" {
        warnings.push(difficulty_warning());
    }
    // Open mode names a policy plugin that could not be consulted.
    warnings.extend(admitted.policy_warnings.into_iter().map(Value::String));
    if !warnings.is_empty() {
        out["warnings"] = Value::Array(warnings);
    }
    out
}

fn active(task: &Value) -> bool {
    matches!(task["state"].as_str(), Some("queued" | "running"))
}

/// What the caller of a retry asked for.
#[derive(Clone, Copy, Default)]
struct Ask<'a> {
    expect_rev: Option<f64>,
    executor: Option<&'a str>,
    from_panel: bool,
    answer: Option<&'a str>,
    feedback: Option<&'a str>,
    /// Set by a review only; without `feedback` that is its `retry` verdict.
    cancel: Option<&'a crate::task_review_native::Cancellation>,
}

/// The brief a retry starts from, and the placement it keeps. The caller holds the clean locks of
/// `locks`, the task and its retry ancestors.
fn retry_request(
    ctx: &Ctx,
    task: &Value,
    ask: Ask,
    locks: &[String],
) -> Result<DelegateRequest<'static>, CoreError> {
    let id = task["id"].as_str().unwrap_or_default().to_owned();
    if task["kind"] == "orchestrate" {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Orchestrator turns are started by the workflow engine and run only on the run's planner",
        )
        .hint("Change the planner with run.set_planner."));
    }
    let repo_dir = task["brief"]["repo"].as_str().unwrap_or_default();
    if !std::path::Path::new(repo_dir).is_dir() {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("repo does not exist: {repo_dir}"),
        ));
    }
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    // The repository is identified again (its git common directory), not taken from the record:
    // a checkout that now belongs to another repository is not the one the task ran in.
    let repo = policy_repo(ctx, repo_dir, &projects)?;
    if let Some(recorded) = task["repo"]["key"].as_str()
        && task["repo"].get("identityUnverified").is_none()
        && repo.get("identityUnverified").is_none()
        && repo["key"].as_str() != Some(recorded)
    {
        return Err(CoreError::new(
            Code::Conflict,
            "the repository's identity changed since the task ran; start a new task",
        ));
    }
    let recorded = [
        &task["result"]["worktree"],
        &task["worktree"],
        if task["run"]["host"].is_null() {
            &task["run"]["workdir"]
        } else {
            &Value::Null
        },
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|p| p.starts_with('/'))
    .map(str::to_owned);
    let mut brief = task["brief"].clone();
    if let Some(note) = ask.feedback.map(str::trim).filter(|n| !n.is_empty()) {
        let merged = [brief["feedback"].as_str().unwrap_or(""), note]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        brief["feedback"] = json!(merged);
    }
    let mut input = json!({"repoValidated": true, "retryOf": id, "force": task["force"] == true});
    let mut worktree_reason = task["placement"]["reason"].clone();
    let mut placement = ["current", "new"]
        .iter()
        .find(|v| task["placement"]["requested"] == **v)
        .map(|v| json!(v));
    let mut executor_id = ask.executor.map(str::to_owned);
    let mut answer_base: Option<String> = None;
    if let Some(text) = ask.answer {
        let waiting = task["state"] == "needs_input"
            && task["question"].is_object()
            && task["question"].get("answer").is_none()
            && task["retriedBy"].is_null();
        if !waiting {
            return Err(CoreError::new(
                Code::Conflict,
                "task is not waiting for an answer",
            ));
        }
        executor_id = [
            &task["result"]["executor"],
            &task["executor"],
            &task["attempts"][task["attempts"]
                .as_array()
                .map_or(0, Vec::len)
                .saturating_sub(1)]["executor"],
            &task["requestedExecutor"],
        ]
        .into_iter()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .map(str::to_owned);
        if executor_id.is_none() {
            return Err(CoreError::new(
                Code::InvalidInput,
                "task has no executor to answer on",
            ));
        }
        let mut qa = brief["qa"].as_array().cloned().unwrap_or_default();
        qa.push(json!({"q": task["question"]["text"], "a": text}));
        brief["qa"] = Value::Array(qa);
        if let Some(path) = &recorded {
            // The clean locks are held: a git that never answers must not keep them.
            let argv = ["git", "-C", path, "rev-parse", "--verify", "HEAD"];
            let head = pacer_repos::run(&argv, None, std::time::Duration::from_secs(10));
            let sha = head.stdout.trim();
            match head.code {
                0 if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    answer_base = Some(sha.to_owned());
                }
                _ if task["run"]["host"].is_null() && !std::path::Path::new(path).exists() => {
                    return Err(CoreError::new(
                        Code::Conflict,
                        "the asking executor's worktree is unavailable; restore it before answering",
                    ));
                }
                _ => {
                    return Err(CoreError::new(
                        Code::InvalidInput,
                        "cannot read the asking executor's worktree head",
                    ));
                }
            }
        } else if task["baseSha"].is_string() && task["worktreeReleased"] == true {
            answer_base = task["baseSha"].as_str().map(str::to_owned);
        }
        if let Some(base) = &answer_base {
            brief["base"] = json!(base);
        }
        if task["placement"]["mode"] == "new" || task["run"]["mode"] == "new" {
            placement = Some(json!("new"));
        }
    }
    if ask.answer.is_none() {
        let run_base = crate::workflow_step_ops::retry_base(ctx, &id)?;
        // A `retry` verdict on a run's task starts from the run branch (`freshFromRunBranch`).
        let from_run = run_base.is_some() && ask.cancel.is_some() && ask.feedback.is_none();
        let (checkout, afresh) = if from_run {
            (
                None,
                Some("run-branch retry starts from the current run branch tip"),
            )
        } else {
            pacer_cleanup::retry_checkout(ctx, task, recorded.as_deref(), locks)
                .map_err(|e| CoreError::new(Code::Conflict, e))?
        };
        if let Some(reason) = afresh {
            placement = Some(json!("new"));
            worktree_reason = json!(reason);
        }
        if let Some(path) = checkout {
            input["reuseWorktree"] = json!(path);
            input["baseBranch"] = task["baseBranch"].clone();
            input["baseSha"] = task["baseSha"].clone();
        }
        if let Some(base) = run_base {
            brief["base"] = json!(base);
        }
    }
    input["brief"] = brief;
    input["title"] = json!(pacer_read_model::tasks::task_title(task));
    for (key, value) in [
        ("difficulty", &task["difficulty"]),
        ("difficultySource", &task["difficultySource"]),
        ("model", &task["model"]),
        ("kind", &task["kind"]),
        ("group", &task["group"]),
    ] {
        if !value.is_null() {
            input[key] = value.clone();
        }
    }
    input["timeoutMin"] = json!(task["timeoutS"].as_f64().unwrap_or(1800.0) / 60.0);
    if let Some(placement) = placement {
        input["worktree"] = placement;
    }
    if !worktree_reason.is_null() {
        input["worktree_reason"] = worktree_reason;
    }
    if let Some(executor) = executor_id {
        input["executor"] = json!(executor);
    }
    if task["interactive"].is_boolean() {
        input["interactive"] = task["interactive"].clone();
    }
    let mut request = DelegateRequest::new(input, repo_dir);
    request.repo_ref = Some(repo);
    request.source = task["source"].as_str().map(str::to_owned);
    request.force = task["force"] == true;
    request.retry_of = Some(id);
    request.origin = task["origin"].as_str().map(str::to_owned);
    if ask.from_panel {
        request.extra.insert("fromPanel".into(), json!(true));
    }
    Ok(request)
}

fn open_task(ctx: &Ctx, id: &str) -> Result<(TaskStore, Value), CoreError> {
    if !pacer_store::is_task_id(id) {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(store_error)?;
    let task = store
        .read(id)
        .map_err(store_error)?
        .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;
    Ok((store, task))
}

fn changed(ctx: &Ctx, task: &Value) -> CoreError {
    let mut data = Map::new();
    if let Ok(mut store) = TaskStore::open(&ctx.pacer_home)
        && let Ok(api) = project(ctx, &mut store, task)
    {
        data.insert("task".into(), api);
    }
    CoreError::new(Code::Conflict, "task changed").data(data)
}

/// One retry (`retryTask`): `answer` makes it the answer to the task's open question.
pub(super) fn retry_one(
    ctx: &Ctx,
    id: &str,
    expect_rev: Option<f64>,
    executor: Option<&str>,
    from_panel: bool,
    answer: Option<&str>,
) -> Result<(Value, Value), CoreError> {
    let ask = Ask {
        expect_rev,
        executor,
        from_panel,
        answer,
        ..Default::default()
    };
    let (mut store, task) = open_task(ctx, id)?;
    let named = expect_rev.is_some();
    write_unnamed(
        &mut store,
        task,
        named,
        |_| true,
        |_, _| retry_inner(ctx, id, ask).map_err(moved),
    )
}

/// `send_back` and `retry` of a review: another task with the reviewer's note in its brief.
pub(crate) fn retry_with_feedback(
    ctx: &Ctx,
    id: &str,
    expect_rev: Option<f64>,
    executor: Option<&str>,
    feedback: Option<&str>,
    cancel: &crate::task_review_native::Cancellation,
) -> Result<(Value, Value), CoreError> {
    let ask = Ask {
        expect_rev,
        executor,
        feedback,
        cancel: Some(cancel),
        ..Default::default()
    };
    retry_inner(ctx, id, ask)
}

fn retry_inner(ctx: &Ctx, id: &str, ask: Ask) -> Result<(Value, Value), CoreError> {
    ask.cancel.map_or(Ok(()), |c| c.check())?;
    open_task(ctx, id)?;
    // The checkout may be an ancestor's: hold their clean locks from before it is chosen until the
    // successor is linked, or a clean-up in progress deletes the checkout the retry just chose.
    let locks = pacer_cleanup::retry_lock_ids(ctx, id);
    #[cfg(test)]
    super::tests::before_clean_locks();
    let retried =
        pacer_cleanup::with_clean_locks(ctx, &locks, || retry_locked(ctx, id, ask, &locks));
    let unlocked = |e| format!("could not lock {id} for retry: {e}");
    retried.map_err(|e| CoreError::new(Code::Unavailable, unlocked(e)))?
}

/// The retry itself. The caller holds the clean locks of `locks`: the task and its retry ancestors.
fn retry_locked(
    ctx: &Ctx,
    id: &str,
    ask: Ask,
    locks: &[String],
) -> Result<(Value, Value), CoreError> {
    let (mut store, task) = open_task(ctx, id)?;
    let expected = ask.expect_rev;
    if expected.is_some_and(|rev| task["rev"].as_f64() != Some(rev)) {
        return Err(changed(ctx, &task));
    }
    if let Some(prior) = task["retriedBy"].as_str()
        && let Some(prior) = store.read(prior).map_err(store_error)?
        && active(&prior)
    {
        return Err(CoreError::new(
            Code::Conflict,
            format!(
                "{id} already has an active retry {}",
                prior["id"].as_str().unwrap_or("")
            ),
        ));
    }
    if pacer_lifecycle::work_node_exists(&mut store, id) != Some(false) {
        return Err(CoreError::new(
            Code::Unavailable,
            "retrying managed work as a new task is not available",
        ));
    }
    if let Some(why) = pacer_interactive::survivor::unconfirmed(ctx, &task) {
        return Err(CoreError::new(Code::Conflict, why));
    }
    let mut request = retry_request(ctx, &task, ask, locks)?;
    let rev = task["rev"].clone();
    let owned = id.to_owned();
    let answer_text = ask.answer.map(str::to_owned);
    let before_cancel = ask.cancel.cloned();
    let reused = request.raw["reuseWorktree"]
        .as_str()
        .map(std::path::PathBuf::from);
    let busy_ctx = ctx.clone();
    request.before_create = Some(Box::new(move |state: &mut AdmissionState| {
        if let Some(cancel) = &before_cancel {
            cancel
                .check()
                .map_err(|e| AdmissionError::conflict(e.message))?;
        }
        let current = state.read(&owned)?;
        if current.as_ref().is_none_or(|t| t["rev"] != rev) {
            return Err(AdmissionError::conflict(
                "Task changed during retry admission",
            ));
        }
        // `commitDelegate`: a live added agent, a check or another active task keeps the checkout.
        // Asked here, under the clean locks and `session-create`, which every start in it takes.
        if let Some(path) = &reused
            && pacer_sessions::agents::workspace_busy(&busy_ctx, path, None)
                .map_err(|e| AdmissionError::conflict(e.message))?
        {
            return Err(AdmissionError::conflict(
                "Another task owns the retained checkout",
            ));
        }
        Ok(())
    }));
    let owned = id.to_owned();
    let now = ctx.now;
    let retry_ctx = ctx.clone();
    request.after_create = Some(Box::new(
        move |state: &mut AdmissionState, created: &Value| {
            let next = created["id"].clone();
            state
                .tasks
                .update_current(&owned, now, |t| {
                    t["retriedBy"] = next.clone();
                    if let Some(text) = &answer_text {
                        t["question"]["answer"] = json!(text);
                        t["question"]["answeredAt"] = json!(now);
                    }
                    Ok(())
                })
                .map_err(AdmissionError::from)?;
            crate::workflow_step_ops::adopt_retry(
                &retry_ctx,
                state.tasks.connection().map_err(AdmissionError::from)?,
                &owned,
                next.as_str().unwrap_or_default(),
            )
            .map_err(|e| AdmissionError(e.message))?;
            Ok(())
        },
    ));
    #[cfg(test)]
    super::tests::before_save();
    ask.cancel.map_or(Ok(()), |c| c.check())?;
    let mut admission = state(ctx)?;
    let retry = admit(ctx, &mut admission, &Host { ctx }, request)
        .map_err(core_error)?
        .task;
    let of = admission
        .read(id)
        .map_err(|e| store_error(e.0))?
        .unwrap_or(task);
    Ok((retry, of))
}

fn pair(retry: &Value, of: &Value) -> Value {
    json!({"retry": retry, "of": of})
}

/// The task and its work node, `None` for a task that is not managed work.
fn managed(ctx: &Ctx, id: &str) -> Result<Option<(Value, Value)>, CoreError> {
    let mut store = state(ctx)?;
    let Some(work) = store.work(id).map_err(|e| store_error(e.0))? else {
        return Ok(None);
    };
    let task = store.read(id).map_err(|e| store_error(e.0))?;
    Ok(task.map(|task| (task, work)))
}

/// `userStartedRetry`: a person's own managed root restarts in place through the `dispatch.retry`
/// path. `None` for a task that is not managed work.
fn managed_retry(
    ctx: &Ctx,
    id: &str,
    p: &Object,
    refusal: &str,
) -> Result<Option<Value>, CoreError> {
    let Some((task, work)) = managed(ctx, id)? else {
        return Ok(None);
    };
    let rev = p.get("expect_rev").and_then(Value::as_f64);
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(store_error)?;
    write_unnamed(
        &mut store,
        task,
        rev.is_some(),
        |_| true,
        |_, task| {
            #[cfg(test)]
            super::tests::before_save();
            let params = work_restart::task_retry_params(
                task,
                &work,
                rev.map(|rev| rev as i64),
                p.get("executor").and_then(Value::as_str),
                refusal,
            )?;
            restart(ctx, "dispatch.retry", &params, false)
                .map(Some)
                .map_err(moved)
        },
    )
}

/// The refusal of `task.answer` on managed work that comes before every other check.
pub(super) fn answer_refusal(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    match managed(ctx, id)? {
        Some((task, _)) => work_restart::task_answer_continues(&task, live_question(&task)),
        None => Ok(()),
    }
}

pub(super) fn retry(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    if let Some(retry) = managed_retry(
        ctx,
        p["id"].as_str().unwrap_or_default(),
        p,
        "Use dispatch.retry with a requestId and revision for managed work",
    )? {
        return Ok(pair(&retry, &retry));
    }
    let (retry, of) = retry_one(
        ctx,
        p["id"].as_str().unwrap_or_default(),
        p.get("expect_rev").and_then(Value::as_f64),
        p.get("executor").and_then(Value::as_str),
        p.get("from_panel") == Some(&json!(true)),
        None,
    )?;
    Ok(pair(&summary(&retry), &summary(&of)))
}

pub(super) fn retry_all(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    let mut seen = std::collections::HashSet::new();
    let (mut retried, mut skipped) = (vec![], vec![]);
    for id in p["ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !seen.insert(id) {
            continue;
        }
        let result = managed_retry(
            ctx,
            id,
            p,
            "Use dispatch.submit for a new work root; task.retry does not preserve delegation policy",
        )
        .and_then(|managed| match managed {
            Some(retry) => Ok(pair(&retry, &retry)),
            None => retry_one(
                ctx,
                id,
                None,
                p.get("executor").and_then(Value::as_str),
                p.get("from_panel") == Some(&json!(true)),
                None,
            )
            .map(|(retry, of)| pair(&summary(&retry), &summary(&of))),
        });
        match result {
            Ok(pair) => retried.push(pair),
            Err(error) if error.code == Code::Conflict => {
                skipped.push(json!({"id": id, "reason": "retry already running"}));
            }
            Err(error) if matches!(error.code, Code::Internal) => return Err(error),
            Err(error) => skipped.push(json!({"id": id, "reason": error.message})),
        }
    }
    Ok(json!({"retried": retried, "skipped": skipped}))
}

/// `task.answer` (R48): the live attempt's open question first, then a resumed turn on the
/// task's harness session, then a retry with the answer in its brief.
pub(super) fn answer(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    let id = p["id"].as_str().unwrap_or_default();
    let text = p["text"].as_str().unwrap_or_default();
    let expect_rev = p.get("expect_rev").and_then(Value::as_f64);
    let (mut store, task) = open_task(ctx, id)?;
    if expect_rev.is_some_and(|rev| task["rev"].as_f64() != Some(rev)) {
        return Err(changed(ctx, &task));
    }
    let managed = pacer_lifecycle::work_node_exists(&mut store, id);
    if managed.is_none() {
        return Err(CoreError::new(
            Code::Internal,
            format!("the work record of task {id} could not be read"),
        ));
    }
    if !input_available(&task) && live_question(&task) {
        if expect_rev.is_none() && task["question"]["lastAnswer"] == text {
            return Err(CoreError::new(Code::Conflict, REPEATED)
                .hint("To give the same answer to the new question, name the task's revision."));
        }
        let task = answer_live_question(ctx, &mut store, &task, text)?;
        return Ok(continued(&summary(&task)));
    }
    let (asked, named) = (task.clone(), expect_rev.is_some());
    let stands = |now: &Value| same_question(&asked, now);
    write_unnamed(&mut store, task, named, stands, |store, task| {
        #[cfg(test)]
        super::tests::before_save();
        answer_read(ctx, store, task, managed == Some(true), expect_rev, text)
    })
}

/// The reply when the task itself goes on.
fn continued(task: &Value) -> Value {
    json!({"task": task, "retry": task})
}

/// The answer to the question `task` shows, as it was just read.
fn answer_read(
    ctx: &Ctx,
    store: &mut TaskStore,
    task: &Value,
    managed: bool,
    expect_rev: Option<f64>,
    text: &str,
) -> Result<Value, Refused<CoreError>> {
    let id = task["id"].as_str().unwrap_or_default();
    if input_available(task) {
        let task = pacer_interactive::answer::answer(ctx, store, task, expect_rev, text).map_err(
            |refused| match refused {
                NotWaiting => Refused::Moved(refused.into_core()),
                _ => Refused::Final(refused.into_core()),
            },
        )?;
        return Ok(continued(&summary(&task)));
    }
    if managed {
        // Never the plain retry below: it would drop the work's delegation policy.
        let params = work_restart::task_answer_params(task, text, &|e| executor_usable(ctx, e))?;
        let queued = restart(ctx, "dispatch.answer", &params, true).map_err(moved)?;
        return Ok(continued(&queued));
    }
    let waiting = task["state"] == "needs_input" && same_question(task, task);
    if waiting && pacer_lifecycle::resumable_session(task).is_some() {
        let rev = task["rev"].as_i64().unwrap_or_default();
        let turn = pacer_lifecycle::Turn::Answer(text.to_owned());
        let queued = pacer_cleanup::with_clean_locks(ctx, &[id.to_owned()], || {
            pacer_lifecycle::resume_turn(store, id, rev, &turn, ctx.now)
        })
        .map_err(|e| {
            CoreError::new(
                Code::Unavailable,
                format!("could not lock {id} to resume: {e}"),
            )
        })?
        .map_err(|error| match error {
            pacer_lifecycle::ResumeError::Conflict { .. } => Refused::Moved(changed(ctx, task)),
            pacer_lifecycle::ResumeError::UnknownTask(id) => {
                CoreError::new(Code::UnknownTask, format!("unknown task {id}")).into()
            }
            pacer_lifecycle::ResumeError::Store(e) => store_error(e).into(),
        })?;
        return Ok(continued(&summary(&queued)));
    }
    // By this revision: the answer never lands on a question asked since.
    let rev = task["rev"].as_f64();
    let (retry, of) = retry_one(ctx, id, rev, None, false, Some(text)).map_err(moved)?;
    Ok(json!({"task": summary(&of), "retry": summary(&retry)}))
}

/// A running attempt that has asked and not been answered.
pub(crate) fn live_question(task: &Value) -> bool {
    task["state"] == "running"
        && task["question"].is_object()
        && task["question"].get("answer").is_none()
        && task["run"]["dir"].is_string()
        && task["run"]["pid"].as_i64().is_some()
}

const REPEATED: &str =
    "this answer was just given to another question; the agent has asked a new one since";

/// How long a live answer waits for the attempt's tracker to deliver it.
const LIVE_DELIVERY: std::time::Duration = std::time::Duration::from_secs(20);

/// R48 step 1: the answer reaches the agent through the attempt's own tracker, in the same
/// process that holds its channel. The open request is read from the attempt's journal before
/// anything is recorded, so a stale question is refused and the stored `question` is untouched.
pub(crate) fn answer_live_question(
    ctx: &Ctx,
    store: &mut TaskStore,
    task: &Value,
    text: &str,
) -> Result<Value, CoreError> {
    use pacer_runner::answer::{AnswerError, Asked, answer_live};
    let id = task["id"].as_str().unwrap_or_default();
    let dir = std::path::PathBuf::from(task["run"]["dir"].as_str().unwrap_or_default());
    let pid = task["run"]["pid"]
        .as_i64()
        .and_then(|p| i32::try_from(p).ok());
    let delivered = pid
        .zip(Asked::of(&task["question"]))
        .ok_or_else(|| CoreError::new(Code::Conflict, "task is not waiting for a live answer"))
        .and_then(|(pid, asked)| {
            answer_live(&dir, pid, asked, text, ctx.now, LIVE_DELIVERY).map_err(|e| match e {
                AnswerError::NoQuestion => {
                    CoreError::new(Code::Conflict, "task is not waiting for a live answer")
                }
                AnswerError::AttemptGone => CoreError::new(
                    Code::Conflict,
                    "attempt gone: its open question ended with it",
                ),
                AnswerError::Duplicate => {
                    CoreError::new(Code::Conflict, "the question was already answered")
                }
                AnswerError::Unreachable => CoreError::new(
                    Code::Unavailable,
                    "the attempt did not take the answer in time; try again",
                ),
                AnswerError::Refused(why) => CoreError::new(Code::Conflict, why),
                AnswerError::Io(why) => CoreError::new(Code::Internal, why),
            })
        })?;
    // The record is left to the tracker: it clears the question when the agent resolves that
    // request. Writing the answer here could land on the agent's next question (B1).
    let _ = (delivered, &store);
    store
        .read(id)
        .map_err(store_error)?
        .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))
}

/// `ask`: record one question for the current attempt. The parent's message (S5) is not sent.
pub(super) fn ask(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    let id = p["id"].as_str().unwrap_or_default();
    let text = p["text"].as_str().unwrap_or_default();
    let (mut store, task) = open_task(ctx, id)?;
    let lock = format!("ask-{id}");
    pacer_foundation::lock::with_lock(ctx, &lock, Default::default(), || {
        let current = store.read(id).map_err(store_error)?.unwrap_or(task);
        if current["question"].is_object() && current["question"].get("answer").is_none() {
            return Err(CoreError::new(
                Code::Conflict,
                "already asked; stop and wait for the answer",
            ));
        }
        if current["state"] != "running" {
            return Err(CoreError::new(Code::Conflict, "task is not running"));
        }
        let asked = store
            .update_current(id, ctx.now, |t| {
                t["question"] = json!({"text": text, "at": ctx.now});
                Ok(())
            })
            .map_err(store_error)?;
        project(ctx, &mut store, &asked)
    })
    .map_err(store_error)?
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_lifecycle::policy::{PolicyPoint, PolicyRefusal};
    use std::time::{Duration, Instant};

    fn apply(strategy: Option<&str>) -> Result<(), PolicyRefusal> {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        std::fs::create_dir_all(&home).unwrap();
        if let Some(text) = strategy {
            std::fs::write(home.join("strategy.yaml"), text).unwrap();
        }
        let ctx = Ctx::with(home.clone(), home, Default::default(), 0.0);
        Host { ctx: &ctx }
            .policy()
            .apply(
                PolicyPoint::Delegate,
                &json!({"goal": "g", "repo": "/r", "kind": null,
                        "requestedExecutor": null, "placement": "auto"}),
                Instant::now() + Duration::from_secs(1),
            )
            .map(|_| ())
    }

    #[test]
    fn a_strategy_that_cannot_be_read_denies_and_a_missing_one_has_no_policy() {
        // A truncated save may hold a closed policy: never read as "open, no plugins".
        let err = apply(Some("planner: [unclosed\nplugins: {")).unwrap_err();
        assert!(
            matches!(&err, PolicyRefusal::NotAllowed { plugin, .. } if plugin == "strategy"),
            "{err:?}"
        );
        assert!(apply(None).is_ok());
    }
}
