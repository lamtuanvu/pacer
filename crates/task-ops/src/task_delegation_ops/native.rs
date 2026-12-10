//! The native half of the delegation ops (S1.8): `task.delegate`, `task.retry`,
//! `task.retry_all`, `task.answer` and `task.ask` answered from the Rust store, with the core
//! off. They share one admission (`pacer_lifecycle::admit`); this file is its host: config,
//! repositories, pause, ids and the policy snapshot.
//!
//! What stays outside until a later piece: the drain that starts a queued task (S1.9a), a
//! live-worker answer and `task.send` (S1.11), worktree restore for a retry whose checkout was
//! cleaned (S1.7), managed-dispatch roots (S1.14).
use crate::lifecycle_ops::project_api_task as project;
use pacer_config::strategy::load_strategy;
use pacer_dispatch_ops::policy::{policy_error, policy_repo};
use pacer_engine::pause::read_pause;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::{
    AdmissionError, AdmissionState,
    admit::{AdmitError, AdmitHost, Admitted, DelegateRequest, admit, difficulty_warning},
    policy::{PolicyGate, PolicyMode, PolicyRole, PolicySnapshot},
    read_project_strategies,
};
use pacer_store::TaskStore;
use serde_json::{Map, Value, json};

type Object = Map<String, Value>;

pub(super) struct Host<'a> {
    pub ctx: &'a Ctx,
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
        let strategy = match load_strategy(&self.ctx.pacer_home) {
            Ok(strategy) => strategy,
            // No strategy at all has no plugins. One that cannot be read (a save in progress,
            // a bad edit) may hold a closed policy: deny rather than guess "open".
            Err(pacer_config::strategy::StrategyError::Missing(_)) => Value::Null,
            Err(error) => {
                return PolicyGate::new(
                    PolicySnapshot {
                        mode: Some(PolicyMode::Closed),
                        installed: vec![],
                        unavailable: vec![("strategy".into(), error.to_string())],
                    },
                    vec![],
                );
            }
        };
        let plugins = &strategy["plugins"];
        let closed = plugins["policy"]["mode"] == "closed";
        let disabled: Vec<&str> = plugins["disabled"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let provider = pacer_lifecycle::policy::provider(&self.ctx.pacer_home);
        let mut installed: Vec<String> = plugins["installed"]
            .as_object()
            .into_iter()
            .flatten()
            // `policy` is absent on legacy grants: only an explicit `false` opts out (TS
            // `policyUnavailable`), so a grant without the key is a policy this build cannot
            // run. With the plugin owner present the manifest decides, not a flag in a file a
            // person can edit: every enabled grant is asked.
            .filter(|(id, grant)| {
                (provider.is_some() || grant["policy"] != false) && !disabled.contains(&id.as_str())
            })
            .map(|(id, _)| id.clone())
            .collect();
        installed.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        // Inside `pacer serve` the plugin owner answers for each granted plugin (S2.13). With
        // no owner nothing can run a policy: every grant stays an unavailable policy, which
        // closed mode refuses and open mode notes.
        let mut hooks = Vec::new();
        if let Some(provider) = provider {
            let mut consulted = Vec::new();
            let mut unverified = Vec::new();
            for id in installed {
                match provider.resolve(self.ctx, &id) {
                    PolicyRole::Hook(hook) => {
                        hooks.push(hook);
                        consulted.push(id);
                    }
                    PolicyRole::NotPolicy => {}
                    PolicyRole::Unavailable(why) => unverified.push((id, why)),
                }
            }
            installed = consulted;
            return PolicyGate::new(
                PolicySnapshot {
                    mode: Some(mode(closed)),
                    installed,
                    unavailable: unverified,
                },
                hooks,
            );
        }
        PolicyGate::new(
            PolicySnapshot {
                mode: Some(mode(closed)),
                installed,
                unavailable: vec![],
            },
            hooks,
        )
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
}

fn mode(closed: bool) -> PolicyMode {
    if closed {
        PolicyMode::Closed
    } else {
        PolicyMode::Open
    }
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

pub(super) fn core_error(error: AdmitError) -> CoreError {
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
fn summary(task: &Value) -> Value {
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

fn state(ctx: &Ctx) -> Result<AdmissionState, CoreError> {
    AdmissionState::open(&ctx.pacer_home).map_err(|e| store_error(e.0))
}

pub(super) fn delegate(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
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
        p.get("source")
            .and_then(Value::as_str)
            .unwrap_or("planner")
            .into(),
    );
    request.force = p.get("force") == Some(&json!(true));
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

/// The brief a retry starts from, and the placement it keeps.
struct Retried {
    request: DelegateRequest<'static>,
}

fn retry_request(
    ctx: &Ctx,
    task: &Value,
    executor: Option<&str>,
    from_panel: bool,
    answer: Option<&str>,
) -> Result<Retried, CoreError> {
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
    let repo = match task["repo"]
        .as_object()
        .filter(|r| r.get("identityUnverified").is_none())
    {
        Some(repo) => Value::Object(repo.clone()),
        None => policy_repo(ctx, repo_dir, &projects)?,
    };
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
    let mut input = json!({"repoValidated": true, "retryOf": id, "force": task["force"] == true});
    let mut worktree_reason = task["placement"]["reason"].clone();
    let mut placement = ["current", "new"]
        .iter()
        .find(|v| task["placement"]["requested"] == **v)
        .map(|v| json!(v));
    let mut executor_id = executor.map(str::to_owned);
    let mut answer_base: Option<String> = None;
    if let Some(text) = answer {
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
            let head = std::process::Command::new("git")
                .args(["-C", path, "rev-parse", "--verify", "HEAD"])
                .output();
            match head {
                Ok(o)
                    if o.status.success()
                        && o.stdout.len() >= 40
                        && String::from_utf8_lossy(&o.stdout[..40])
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit()) =>
                {
                    answer_base = Some(String::from_utf8_lossy(&o.stdout[..40]).into_owned());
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
    } else {
        let reuse =
            recorded.filter(|p| task["run"]["host"].is_null() && std::path::Path::new(p).is_dir());
        match reuse {
            Some(path) => {
                input["reuseWorktree"] = json!(path);
                input["baseBranch"] = task["baseBranch"].clone();
                input["baseSha"] = task["baseSha"].clone();
            }
            None if task["result"]["worktree"].is_string() || task["worktree"].is_string() => {
                // The checkout is gone and S1.7 restores branches: start a fresh one.
                placement = Some(json!("new"));
                worktree_reason =
                    json!("previous worktree and branch are gone; creating a new worktree");
            }
            None => {}
        }
    }
    input["brief"] = brief;
    input["title"] = json!(
        task["title"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
    );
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
    if task["interactive"] == json!(false) {
        input["interactive"] = json!(false);
    }
    let mut request = DelegateRequest::new(input, repo_dir);
    request.repo_ref = Some(repo);
    request.source = task["source"].as_str().map(str::to_owned);
    request.force = task["force"] == true;
    request.retry_of = Some(id);
    request.origin = task["origin"].as_str().map(str::to_owned);
    if from_panel {
        request.extra.insert("fromPanel".into(), json!(true));
    }
    Ok(Retried { request })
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
    let (mut store, task) = open_task(ctx, id)?;
    if expect_rev.is_some_and(|rev| task["rev"].as_f64() != Some(rev)) {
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
    if task["interactionMode"] == "conversation"
        || pacer_lifecycle::work_node_exists(&mut store, id) != Some(false)
    {
        return Err(CoreError::new(
            Code::Unavailable,
            "retrying or answering an interactive or managed task is not available in this build yet",
        ));
    }
    let Retried { mut request } = retry_request(ctx, &task, executor, from_panel, answer)?;
    let rev = task["rev"].clone();
    let owned = id.to_owned();
    let answer_text = answer.map(str::to_owned);
    let own_ctx = ctx.clone();
    request.before_create = Some(Box::new(move |state: &mut AdmissionState| {
        let current = state.read(&owned)?;
        if current.as_ref().is_none_or(|t| t["rev"] != rev) {
            return Err(AdmissionError::conflict(
                "Task changed during retry admission",
            ));
        }
        let _ = &own_ctx;
        Ok(())
    }));
    let owned = id.to_owned();
    let now = ctx.now;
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
            Ok(())
        },
    ));
    let host = Host { ctx };
    let mut admission = state(ctx)?;
    let admitted = admit(ctx, &mut admission, &host, request).map_err(core_error)?;
    let retry = admitted.task;
    let of = admission
        .read(id)
        .map_err(|e| store_error(e.0))?
        .unwrap_or(task);
    Ok((retry, of))
}

fn pair(retry: &Value, of: &Value) -> Value {
    json!({"retry": summary(retry), "of": summary(of)})
}

pub(super) fn retry(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    let (retry, of) = retry_one(
        ctx,
        p["id"].as_str().unwrap_or_default(),
        p.get("expect_rev").and_then(Value::as_f64),
        p.get("executor").and_then(Value::as_str),
        p.get("from_panel") == Some(&json!(true)),
        None,
    )?;
    Ok(pair(&retry, &of))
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
        match retry_one(
            ctx,
            id,
            None,
            p.get("executor").and_then(Value::as_str),
            p.get("from_panel") == Some(&json!(true)),
            None,
        ) {
            Ok((retry, of)) => retried.push(json!({"of": summary(&of), "retry": summary(&retry)})),
            Err(error)
                if error.code == Code::Conflict
                    && error.message.contains("already has an active retry")
                    || error.message == "retry already running" =>
            {
                skipped.push(json!({"id": id, "reason": "retry already running"}));
            }
            Err(error) if matches!(error.code, Code::Internal) => return Err(error),
            Err(error) => skipped.push(json!({"id": id, "reason": error.message})),
        }
    }
    Ok(json!({"retried": retried, "skipped": skipped}))
}

pub(super) fn answer(ctx: &Ctx, p: &Object) -> Result<Value, CoreError> {
    let id = p["id"].as_str().unwrap_or_default();
    let text = p["text"].as_str().unwrap_or_default();
    let (retry, of) = retry_one(
        ctx,
        id,
        p.get("expect_rev").and_then(Value::as_f64),
        None,
        false,
        Some(text),
    )?;
    Ok(json!({"task": summary(&of), "retry": summary(&retry)}))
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
