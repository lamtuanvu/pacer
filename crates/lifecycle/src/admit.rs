//! Native delegate admission (R25-R28, FIX6, FIX7, DROP3): the one path `task.delegate`,
//! `task.retry`, `task.retry_all` and `task.answer` share (`src/core/tasks.ts` `delegate` and
//! `src/tasks/api.ts` `prepareDelegate`/`commitDelegate`).
//!
//! Order, as in the TypeScript:
//! 1. `request_id` idempotency under `delegate-request-<sha256>` (R26);
//! 2. validation and the prepared receipt, with the repository directory identity checked
//!    before and after the policy hook (R27, R28a);
//! 3. under `session-create`: the duplicate-brief check (FIX6), then the task row, paused
//!    queueing (R28) and, for managed dispatch, the work node.
//!
//! The drain and every process effect are S1.9a and later; a task created here is `queued`.
use crate::{
    AdmissionError, AdmissionState, DelegateAdmissionSnapshot, PolicyAmendment,
    map_policy_amendment,
    policy::{PolicyGate, PolicyPoint, PolicyRefusal},
    prepare_delegate_admission,
};
use pacer_foundation::{
    Ctx,
    lock::{LockError, LockOptions, with_lock},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const DEFAULT_TIMEOUT_MIN: f64 = 30.0;
const REQUEST_WINDOW_S: f64 = 600.0;
/// The whole decision (TS `POLICY_AGGREGATE_MS`); each plugin gets at most 3 s of it.
const POLICY_DEADLINE: Duration = Duration::from_secs(10);
const DIFFICULTIES: &str = "difficulty_missing";

/// What admission asks of its host (config, repos, clock, ids), so the crate keeps its layer.
pub trait AdmitHost {
    fn strategy(&self) -> Result<Value, AdmissionError>;
    fn projects(&self) -> Result<Value, AdmissionError>;
    /// `registeredRepo`: the registered repository holding `path`, if any.
    fn registered(&self, path: &str) -> Option<Value>;
    /// Runner id to exclusion reason, from the host's evidence.
    fn exclusions(&self, strategy: &Value) -> Value;
    fn paused(&self) -> bool;
    fn policy(&self) -> PolicyGate;
    fn new_task_id(&self, now: f64) -> String;
    fn machine_id(&self) -> Option<String>;
    /// `goalTitle(goal)`.
    fn default_title(&self, goal: &str) -> String;
    /// `strictCandidateSkip`: `None` when a candidate runner can run strict work, else the
    /// `managedSkip` record (`{reason, detail, at}`) that keeps the task unmanaged. The default
    /// refuses: a host that cannot judge readiness registers no strict work.
    fn strict_candidate_skip(
        &self,
        _strategy: &Value,
        _input: &Value,
        _projects: &Value,
        _repo: &Value,
        now: f64,
    ) -> Option<Value> {
        Some(json!({"reason": "unavailable", "detail": "No executor is available", "at": now}))
    }
}

/// Why admission refused, in the API's error vocabulary.
#[derive(Clone, Debug, PartialEq)]
pub enum AdmitError {
    Invalid {
        message: String,
        hint: Option<String>,
    },
    Conflict {
        message: String,
        hint: Option<String>,
    },
    NotAllowed {
        message: String,
        hint: Option<String>,
    },
    Unavailable(String),
    Internal(String),
}

impl AdmitError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid {
            message: message.into(),
            hint: None,
        }
    }
    fn conflict(message: impl Into<String>, hint: Option<&str>) -> Self {
        Self::Conflict {
            message: message.into(),
            hint: hint.map(str::to_owned),
        }
    }
}

impl From<AdmissionError> for AdmitError {
    fn from(AdmissionError(message): AdmissionError) -> Self {
        if let Some(message) = message.strip_prefix("conflict: ") {
            return Self::conflict(message, None);
        }
        if message.starts_with("Child cannot make progress") {
            return Self::NotAllowed {
                message,
                hint: None,
            };
        }
        if message.contains(" is forbidden by project policy for ") {
            return Self::NotAllowed {
                message,
                hint: Some("Choose an allowed executor or edit the project strategy.".into()),
            };
        }
        // `registerWork` refusals: the work graph's limits and lineage rules are not input errors.
        if [
            "Delegation depth limit reached",
            "Descendant limit reached",
            "Ancestor descendant limit reached",
            "Parent cannot delegate",
            "Parent has no work policy",
            "Child repository must match its parent",
            "Child cannot weaken strict delegation enforcement",
            "New managed work requires strict delegation enforcement",
            "Grant does not authorize this parent",
        ]
        .contains(&message.as_str())
        {
            return Self::NotAllowed {
                message,
                hint: None,
            };
        }
        if message.starts_with("Cannot establish repository identity") {
            return Self::Invalid {
                message,
                hint: Some("Restore Git access and retry; project policy cannot safely fall back to global routing.".into()),
            };
        }
        Self::invalid(message)
    }
}

impl From<LockError> for AdmitError {
    fn from(error: LockError) -> Self {
        Self::Internal(error.to_string())
    }
}

type AfterHook<'a> =
    Box<dyn FnOnce(&mut AdmissionState, &Value) -> Result<(), AdmissionError> + 'a>;
type Hook<'a> = Box<dyn FnOnce(&mut AdmissionState) -> Result<(), AdmissionError> + 'a>;

/// One delegation. `raw` is either the public snake_case params or a full input with `brief`
/// (a retry rebuilds its brief from the task).
pub struct DelegateRequest<'a> {
    pub raw: Value,
    pub default_repo: String,
    pub repo_ref: Option<Value>,
    pub source: Option<String>,
    pub origin: Option<String>,
    pub client: Option<String>,
    pub force: bool,
    pub retry_of: Option<String>,
    /// Extra record fields set at creation (`fromPanel`, `callerReach`, ...).
    pub extra: serde_json::Map<String, Value>,
    /// Runs under the creation lock before the row is written; an error aborts with no task.
    pub before_create: Option<Hook<'a>>,
    /// Runs in the same locked section after the row is written (a retry links `retriedBy`).
    pub after_create: Option<AfterHook<'a>>,
    /// The parent work node of a delegated child (`workParent`): the node registers under it.
    pub work_parent: Option<String>,
    /// The idempotency row of a delegated child, written in the same transaction as the task.
    pub work_request: Option<WorkRequest>,
}

/// `work_requests(scope,key,fingerprint,task_id)`: one child per (parent, request).
#[derive(Clone, Debug)]
pub struct WorkRequest {
    pub scope: String,
    pub key: String,
    pub fingerprint: String,
}

impl DelegateRequest<'_> {
    pub fn new(raw: Value, default_repo: impl Into<String>) -> Self {
        Self {
            raw,
            default_repo: default_repo.into(),
            repo_ref: None,
            source: None,
            origin: None,
            client: None,
            force: false,
            retry_of: None,
            extra: serde_json::Map::new(),
            before_create: None,
            after_create: None,
            work_parent: None,
            work_request: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Admitted {
    pub task: Value,
    /// FIX7: `[{code:"difficulty_missing", ...}]` when the brief gave no difficulty.
    pub warnings: Vec<Value>,
    /// Open-mode policy notes for the status document.
    pub policy_warnings: Vec<String>,
    /// The task already existed (the same `request_id` within 600 s).
    pub replay: bool,
}

pub fn difficulty_warning() -> Value {
    json!({"code": DIFFICULTIES, "field": "difficulty", "values": ["simple", "standard", "complex"]})
}

fn request_lock(request_id: &str) -> String {
    format!(
        "delegate-request-{:x}",
        Sha256::digest(request_id.as_bytes())
    )
}

fn brief_key(brief: &Value) -> String {
    let repo = brief["repo"].as_str().unwrap_or("");
    let real =
        std::fs::canonicalize(repo).map_or_else(|_| repo.to_owned(), |p| p.display().to_string());
    json!([
        real,
        brief["goal"].as_str().unwrap_or("").trim(),
        brief["acceptance"].as_str().map_or("", str::trim)
    ])
    .to_string()
}

fn settled(task: &Value) -> bool {
    !matches!(task["state"].as_str(), Some("queued" | "running"))
}

/// The one task that holds this brief, if any. Stopping tasks and settled ones do not count.
fn duplicate_of(
    state: &mut AdmissionState,
    brief: &Value,
) -> Result<Option<String>, AdmissionError> {
    let key = brief_key(brief);
    let live = state.tasks.list_active_and_recent(f64::MAX)?;
    Ok(live
        .iter()
        .filter(|t| !settled(t) && t.get("stopPending").is_none_or(Value::is_null))
        .find(|t| brief_key(&t["brief"]) == key)
        .and_then(|t| t["id"].as_str().map(str::to_owned)))
}

fn policy_input(input: &Value) -> Value {
    let kind = input
        .pointer("/dispatch/kind")
        .or_else(|| input.get("kind"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "goal": input["brief"]["goal"],
        "repo": input["brief"]["repo"],
        "kind": kind,
        "requestedExecutor": input.get("executor").cloned().unwrap_or(Value::Null),
        "placement": input.get("worktree").cloned().unwrap_or_else(|| json!("auto")),
    })
}

fn refuse(refusal: PolicyRefusal) -> AdmitError {
    match refusal {
        PolicyRefusal::Unavailable(message) => AdmitError::Unavailable(message),
        PolicyRefusal::NotAllowed { reason, plugin } => AdmitError::NotAllowed {
            message: reason,
            hint: Some(format!("plugin {plugin}")),
        },
    }
}

fn snapshot(
    host: &dyn AdmitHost,
    state: &mut AdmissionState,
    request: &DelegateRequest<'_>,
    repo: &str,
) -> Result<DelegateAdmissionSnapshot, AdmissionError> {
    let (parent, work, root) = match request.work_parent.as_deref() {
        Some(id) => {
            let work = state.work(id)?;
            let root = match work.as_ref().and_then(|w| w["rootId"].as_str()) {
                Some(root) => state.work(root)?,
                None => None,
            };
            (Some(state.read(id)?.unwrap_or(Value::Null)), work, root)
        }
        None => (None, None, None),
    };
    let strategy = host.strategy()?;
    let registered = host.registered(repo);
    let repo_ref = request.repo_ref.clone().or_else(|| registered.clone());
    Ok(DelegateAdmissionSnapshot {
        exclusions: host.exclusions(&strategy),
        strategy,
        projects: host.projects()?,
        repo: repo_ref.unwrap_or(Value::Null),
        registered,
        parent,
        work,
        root,
        active: None,
        candidates: None,
        context: None,
    })
}

fn find_prior(
    state: &mut AdmissionState,
    request_id: &str,
    now: f64,
) -> Result<Option<Value>, AdmissionError> {
    Ok(state
        .tasks
        .list_active_and_recent(now - REQUEST_WINDOW_S)?
        .into_iter()
        .find(|t| {
            t["requestId"].as_str() == Some(request_id)
                && t["createdAt"]
                    .as_f64()
                    .is_some_and(|at| (0.0..=REQUEST_WINDOW_S).contains(&(now - at)))
        }))
}

/// Admit one delegation. `Err` creates no task.
pub fn admit(
    ctx: &Ctx,
    state: &mut AdmissionState,
    host: &dyn AdmitHost,
    request: DelegateRequest<'_>,
) -> Result<Admitted, AdmitError> {
    let request_id = request
        .raw
        .get("request_id")
        .or_else(|| request.raw.get("requestId"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(request_id) = request_id else {
        return admit_unkeyed(ctx, state, host, request, None);
    };
    let name = request_lock(&request_id);
    let opts = LockOptions {
        timeout: Duration::from_secs(20),
        ..LockOptions::default()
    };
    with_lock(ctx, &name, opts, || {
        admit_unkeyed(ctx, state, host, request, Some(&request_id))
    })?
}

fn admit_unkeyed(
    ctx: &Ctx,
    state: &mut AdmissionState,
    host: &dyn AdmitHost,
    mut request: DelegateRequest<'_>,
    request_id: Option<&str>,
) -> Result<Admitted, AdmitError> {
    let now = ctx.now;
    let default_repo = request.default_repo.clone();
    let before = request.before_create.take();
    let after = request.after_create.take();
    let mut prepared_input = if request.raw.get("brief").is_some() {
        request.raw.clone()
    } else {
        let parsed = crate::parse_delegate_brief(&request.raw, &default_repo)?;
        let mut merged = parsed["input"].clone();
        merged["brief"] = parsed["brief"].clone();
        merged["repoValidated"] = json!(true);
        merged
    };
    if let Some(id) = request_id {
        if let Some(prior) = find_prior(state, id, now)? {
            let same = prior["brief"]["goal"] == prepared_input["brief"]["goal"]
                && prior["brief"]["repo"] == prepared_input["brief"]["repo"];
            if !same {
                return Err(AdmitError::conflict(
                    "request_id was already used for a different brief",
                    Some("use a new request_id for a new task"),
                ));
            }
            return Ok(Admitted {
                task: prior,
                warnings: vec![],
                policy_warnings: vec![],
                replay: true,
            });
        }
        prepared_input["requestId"] = json!(id);
    }
    // Only a delegate or its retry opens a terminal: a child of managed work and a workflow step
    // run headless, whatever their request says.
    if prepared_input["interactive"] == json!(true) && request.work_parent.is_some() {
        return Err(AdmitError::NotAllowed {
            message: "Managed child work cannot run interactively".into(),
            hint: None,
        });
    }
    let repo = prepared_input["brief"]["repo"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let state_cell = RefCell::new(&mut *state);
    let refusal: RefCell<Option<AdmitError>> = RefCell::new(None);
    let gate = host.policy();
    let policy_notes: RefCell<Vec<String>> = RefCell::new(vec![]);
    let paths: Vec<PathBuf> = vec![Path::new(&repo).to_path_buf()];
    let mut prepared = prepare_delegate_admission(
        &prepared_input,
        &default_repo,
        &paths,
        None,
        || snapshot(host, &mut state_cell.borrow_mut(), &request, &repo),
        |candidate| {
            let outcome = gate
                .apply(
                    PolicyPoint::Delegate,
                    &policy_input(candidate),
                    Instant::now() + POLICY_DEADLINE,
                )
                .map_err(|r| {
                    *refusal.borrow_mut() = Some(refuse(r));
                    AdmissionError("policy refused".into())
                })?;
            *policy_notes.borrow_mut() = outcome.warnings;
            Ok(map_policy_amendment(
                candidate,
                &PolicyAmendment::from_value(&json!({
                    "kind": outcome.input["kind"],
                    "requestedExecutor": outcome.input["requestedExecutor"],
                    "placement": outcome.input["placement"],
                })),
            ))
        },
    )
    .map_err(|error| refusal.borrow_mut().take().unwrap_or_else(|| error.into()))?;
    let context = || -> Result<Value, AdmissionError> {
        Ok(snapshot(host, &mut state_cell.borrow_mut(), &request, &repo)?.admission_value())
    };
    let validate = |input: &Value| -> Result<(), AdmissionError> {
        snapshot(host, &mut state_cell.borrow_mut(), &request, &repo)?.validate_input(input)
    };
    let work = prepared.work_options(request.work_parent.is_some());
    let source = request.source.clone();
    let creation = |input: &Value| -> Result<Value, AdmissionError> {
        with_lock(ctx, "session-create", LockOptions::default(), || {
            let mut guard = state_cell.borrow_mut();
            let state: &mut AdmissionState = &mut guard;
            let mut task = build_record(host, &request, input, source.as_deref(), now);
            let mut work = work.clone();
            if work.is_none()
                && user_started(host, state, &request, input, &task)?
            {
                let strategy = host.strategy()?;
                let projects = host.projects()?;
                let repo = request.repo_ref.clone().unwrap_or(Value::Null);
                match host.strict_candidate_skip(&strategy, input, &projects, &repo, now) {
                    Some(skip) => task["managedSkip"] = skip,
                    None => {
                        let mut options = json!({
                            "allowDelegation": true,
                            "delegationEnforcement": "strict",
                            "difficulty": input["difficulty"].as_str().unwrap_or("standard"),
                        });
                        if let Some(model) = input.get("model").filter(|m| !m.is_null()) {
                            options["model"] = model.clone();
                        }
                        work = Some(options);
                    }
                }
            }
            if !request.force
                && let Some(other) = duplicate_of(state, &input["brief"])?
            {
                return Err(AdmissionError::conflict(format!(
                    "same brief is already active in {other}; use force only when concurrent work is intended"
                )));
            }
            if let Some(before) = before {
                before(state)?;
            }
            if host.paused() {
                let queued = state
                    .tasks
                    .list_active_and_recent(f64::MAX)?
                    .iter()
                    .filter(|t| t["state"] == "queued" && !t["queue"].is_null())
                    .count();
                task["queue"] = json!({"reason": "paused", "since": now, "position": queued + 1});
            }
            state.create_child(
                &task,
                work.as_ref(),
                request.work_parent.as_deref(),
                request.work_request.as_ref(),
                now,
            )?;
            if let Some(after) = after {
                after(state, &task)?;
            }
            Ok(task)
        })
        .map_err(|e| AdmissionError(e.to_string()))?
    };
    let task = prepared
        .consume(context, validate, creation)
        .map_err(AdmitError::from)?;
    let warnings = if task["difficultySource"] == "unspecified" {
        vec![difficulty_warning()]
    } else {
        vec![]
    };
    Ok(Admitted {
        task,
        warnings,
        policy_warnings: policy_notes.take(),
        replay: false,
    })
}

/// `userStartedWork`: a person's own root registers as strict managed work so its native
/// subagents are guarded. Not a child, not configured managed dispatch, a human origin, not a
/// conversation, grants to user-started tasks on, and no `grant: false` (a retry inherits
/// whether the task it retries had a work node). An unreadable strategy or store refuses the
/// task, as in TypeScript, so it never runs unguarded without saying so.
fn user_started(
    host: &dyn AdmitHost,
    state: &mut AdmissionState,
    request: &DelegateRequest<'_>,
    input: &Value,
    task: &Value,
) -> Result<bool, AdmissionError> {
    if request.work_parent.is_some()
        || request.origin.as_deref() != Some("human")
        || task["interactionMode"] == "conversation"
    {
        return Ok(false);
    }
    let strategy = host.strategy()?;
    let on = strategy["messaging"]["grants"]["user_started_tasks"]
        .as_str()
        .unwrap_or("on")
        == "on";
    if !on {
        return Ok(false);
    }
    Ok(match input.get("grant").and_then(Value::as_bool) {
        Some(grant) => grant,
        None => match request.retry_of.as_deref() {
            Some(of) => state.work(of)?.is_some(),
            None => true,
        },
    })
}

fn build_record(
    host: &dyn AdmitHost,
    request: &DelegateRequest<'_>,
    input: &Value,
    source: Option<&str>,
    now: f64,
) -> Value {
    let brief = input["brief"].clone();
    let title = input["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(
            || host.default_title(brief["goal"].as_str().unwrap_or("")),
            str::to_owned,
        );
    let difficulty = input
        .get("difficulty")
        .or_else(|| input.pointer("/dispatch/difficulty"))
        .cloned()
        .unwrap_or_else(|| json!("standard"));
    let brief_gave = input.get("difficulty").is_some_and(|d| !d.is_null())
        || input
            .pointer("/dispatch/difficulty")
            .is_some_and(|d| !d.is_null());
    let timeout = input["timeoutMin"].as_f64().unwrap_or(DEFAULT_TIMEOUT_MIN);
    let mut placement =
        json!({"requested": input.get("worktree").cloned().unwrap_or_else(|| json!("auto"))});
    if let Some(reason) = input.get("worktree_reason").filter(|r| !r.is_null()) {
        placement["reason"] = reason.clone();
    }
    let mut task = json!({
        "rev": 1,
        "id": host.new_task_id(now),
        "createdAt": now,
        "title": title,
        "brief": brief,
        "kind": input.get("kind").cloned().unwrap_or(Value::Null),
        "requestedExecutor": input.get("executor").cloned().unwrap_or(Value::Null),
        "timeoutS": (timeout * 60.0).round(),
        "state": "queued",
        "attempts": [],
        "difficulty": difficulty,
        "difficultySource": if brief_gave { json!("brief") } else { json!("unspecified") },
        "source": source.or_else(|| input["source"].as_str()).unwrap_or("planner"),
        "placement": placement,
    });
    if input["interactive"] == json!(false) {
        task["interactive"] = json!(false);
    }
    if input["interactive"] == json!(true) {
        task["interactive"] = json!(true);
        task["interactionMode"] = json!("conversation");
        task["conversation"] = json!({"activity": "starting"});
    }
    if let Some(machine) = host.machine_id() {
        task["machineId"] = json!(machine);
    }
    if let Some(model) = input.get("model").filter(|m| !m.is_null()) {
        task["model"] = model.clone();
    }
    if let Some(id) = input["requestId"].as_str() {
        task["requestId"] = json!(id);
    }
    if let Some(origin) = &request.origin {
        task["origin"] = json!(origin);
    }
    if let Some(repo) = &request.repo_ref {
        task["repo"] = repo.clone();
    }
    if let Some(client) = &request.client {
        task["client"] = json!(client);
    }
    if request.force {
        task["force"] = json!(true);
    }
    if let Some(of) = &request.retry_of {
        task["retryOf"] = json!(of);
    }
    if let Some(group) = input.get("group").filter(|g| !g.is_null()) {
        task["group"] = group.clone();
    }
    // The tree's messaging override (`src/tasks/api.ts:422`); the message policy reads it back.
    if let Some(messaging) = input.get("messaging").filter(|m| !m.is_null()) {
        task["messaging"] = messaging.clone();
    }
    // A retry reuses the previous checkout: the record names it, and the base it began from.
    if let Some(path) = input["reuseWorktree"].as_str() {
        task["worktree"] = json!(path);
        for key in ["baseBranch", "baseSha"] {
            if let Some(value) = input.get(key).filter(|v| !v.is_null()) {
                task[key] = value.clone();
            }
        }
    }
    for (key, value) in &request.extra {
        task[key] = value.clone();
    }
    task
}
