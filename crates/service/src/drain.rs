//! Queue drain in Rust.
//!
//! When no policy plugin and no classifier hook can decide a route, the queue is
//! drained natively through `pacer_lifecycle::drain` (`drainQueue`'s local path).
//! Otherwise the whole decision is sent to Core as `drain.core`: the plugin
//! authority stays in Core until B0c (see `docs/testing/m2-ledger.md`).

use crate::{CoreEffects, LoopError};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::{
    AdmissionError, AdmissionState, DrainOptions, DrainRoute, RepoCheck, RouteAdmission,
    SlotLimits, queue_preflight, read_project_strategies, resolve_runner,
};
use pacer_plugin_host::{Blocker, BlockerKind, begin_blocker};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::HashMap, sync::Arc, time::Duration};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DrainOutcome {
    pub spawned: Vec<String>,
}

/// The effectful launch step, kept behind a trait so the parity harness can
/// record launches instead of spawning `_run` children.
pub trait RunnerSpawn: Send + Sync {
    fn spawn(&self, ctx: &Ctx, task_id: &str, lease: &str) -> Result<Option<u32>, LoopError>;
}

pub struct NativeRunnerSpawn {
    pub self_command: Vec<String>,
}

impl RunnerSpawn for NativeRunnerSpawn {
    fn spawn(&self, ctx: &Ctx, task_id: &str, lease: &str) -> Result<Option<u32>, LoopError> {
        crate::runner_spawn::launch_sync(ctx, &self.self_command, task_id, lease)
    }
}

/// `deps.loadStrategy(ctx)`: the active validated strategy. A missing or invalid
/// strategy is an error here, as it is in `drainQueue`, so the tick fails and
/// every queued task stays queued.
fn strategy(ctx: &Ctx) -> Result<Value, LoopError> {
    load_strategy(&ctx.pacer_home).map_err(|e| LoopError::other(e.to_string()))
}

/// Counts enabled installed plugins that contribute a policy decision. This is
/// `policySummary(ctx).plugins` in `src/plugins/policy.ts`, enough to decide
/// whether Rust may drain on its own.
fn plugin_decides(strategy: &Value) -> bool {
    let plugin_config: Value = strategy.get("plugins").cloned().unwrap_or(Value::Null);
    let installed = &plugin_config["installed"];
    let entries: Vec<(String, &Value)> = if let Some(map) = installed.as_object() {
        map.iter().map(|(id, value)| (id.clone(), value)).collect()
    } else {
        installed
            .as_array()
            .into_iter()
            .flatten()
            .map(|plugin| (plugin["id"].as_str().unwrap_or("").to_owned(), plugin))
            .collect()
    };
    for (id, plugin) in entries {
        if plugin.get("enabled") == Some(&Value::Bool(false)) {
            continue;
        }
        let contributes_policy = ["contributes", "capabilities"].iter().any(|key| {
            plugin[*key]
                .as_array()
                .is_some_and(|list| list.iter().any(|v| v.as_str() == Some("policy")))
        }) || plugin.get("policy").is_some_and(|v| v != &Value::Null);
        if id == "pacer-classify" || id.starts_with("policy") || contributes_policy {
            return true;
        }
    }
    false
}

fn routes(strategy: &Value, task: &Value, machine_guard: Option<Value>) -> Vec<DrainRoute> {
    let requested = task["requestedExecutor"].as_str().filter(|s| !s.is_empty());
    let mut ids: Vec<String> = strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys().cloned())
        .collect();
    if ids.is_empty() {
        ids = strategy["providers"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.keys().cloned())
            .collect();
    }
    ids.sort();
    let mut out = Vec::new();
    for id in ids {
        if let Some(requested) = requested
            && requested != id
        {
            continue;
        }
        let resolved = resolve_runner(strategy, &id);
        let executor = resolved
            .and_then(|r| r["id"].as_str())
            .unwrap_or(&id)
            .to_owned();
        let host = resolved.and_then(|r| r["host"].as_str()).map(str::to_owned);
        let runner = resolved.cloned().unwrap_or_else(|| json!({}));
        let cap = if runner["maxTasks"].is_null() {
            runner["max_tasks"].clone()
        } else {
            runner["maxTasks"].clone()
        };
        let max = cap.as_u64().unwrap_or(1) as usize;
        let host_max = host
            .as_deref()
            .and_then(|host| strategy["hosts"][host]["maxTasks"].as_u64())
            .map(|n| n as usize);
        out.push(DrainRoute {
            executor,
            host,
            limits: SlotLimits {
                executor: max,
                host: host_max,
                local: None,
            },
            machine_guard: machine_guard.clone(),
            excluded: false,
        });
    }
    out
}

fn policy_is_strict(projects: &Value) -> bool {
    projects["projects"]
        .as_object()
        .is_some_and(|p| p.values().any(|p| !p["executors"].is_null()))
}

fn failed_before_policy(report: String) -> Value {
    json!({"status":"failed","executor":null,"model":null,"files":"","report":report,"backend":"direct"})
}

/// The repository step of `drainQueue`: a task keeps a verified `repo`, else the
/// brief's repository is resolved (`resolvePolicyRepo`). Only a failure TypeScript
/// turns into `String(error)` on the task terminates it; it runs before the pause
/// check, as in TypeScript. A lock timeout, a registry conflict or any other
/// infrastructure error skips the task for this tick and leaves it queued.
/// The resolved repository is kept for the later project checks and written onto
/// the task by the drain.
fn repo_preflight(
    ctx: &Ctx,
    strict: &Result<bool, AdmissionError>,
    repos: &RefCell<HashMap<String, Value>>,
    task: &Value,
) -> Result<RepoCheck, AdmissionError> {
    let id = task["id"].as_str().unwrap_or("").to_owned();
    if let Some(repo) = task
        .get("repo")
        .filter(|repo| repo.is_object() && repo["identityUnverified"] != true)
    {
        repos.borrow_mut().insert(id, repo.clone());
        return Ok(RepoCheck::Verified);
    }
    let failed = |report: String| Ok(RepoCheck::Failed(failed_before_policy(report)));
    let strict = match strict {
        Ok(strict) => *strict,
        Err(error) => return failed(format!("CoreError: {}", error.0)),
    };
    match resolve_policy_repo(ctx, task["brief"]["repo"].as_str().unwrap_or(""), strict) {
        Ok(repo) => {
            repos.borrow_mut().insert(id, repo.clone());
            Ok(RepoCheck::Resolved(repo))
        }
        Err(error) if transient(&error) => Err(AdmissionError::conflict(error.message)),
        Err(error) => failed(format!("CoreError: {}", error.message)),
    }
}

/// Errors that say nothing about the task: infrastructure (a held lock, a registry
/// another writer changed) rather than the repository the brief names.
fn transient(error: &CoreError) -> bool {
    matches!(
        error.code,
        Code::Conflict | Code::Internal | Code::Unavailable | Code::RateLimited
    )
}

/// How long a tick waits for the `repos` lock: the loop runs every 500 ms, and the
/// task is simply tried again next tick.
const REPOS_LOCK_WAIT: Duration = Duration::from_millis(250);

/// `resolvePolicyRepo`: an absolute checkout registers, strictly when a project
/// policy names executors; any other value names a registered repository.
fn resolve_policy_repo(ctx: &Ctx, value: &str, strict: bool) -> Result<Value, CoreError> {
    if !std::path::Path::new(value).is_absolute() {
        return pacer_repos::list_repos(ctx, false)?
            .into_iter()
            .find(|known| known.key == value)
            .map(|known| known.to_json())
            .ok_or_else(|| {
                CoreError::new(
                    Code::InvalidInput,
                    "repo must be an absolute path or a registered repo key",
                )
            });
    }
    let options = LockOptions {
        timeout: REPOS_LOCK_WAIT,
        ..Default::default()
    };
    let mut repo = with_lock(ctx, "repos", options, || {
        pacer_repos::register_repo(ctx, value, strict)
    })
    .map_err(|e| CoreError::new(Code::Unavailable, e.to_string()))??;
    repo["path"] = json!(pacer_repos::canonical(value)?);
    if repo["identityUnverified"] == true && strict {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Cannot establish repository identity for project routing",
        ));
    }
    Ok(repo)
}

/// One native drain pass. A desktop reservation refuses the operation lease and
/// leaves the queue untouched, as `beginWorkSync` does in TypeScript.
pub async fn drain_queue(
    ctx: &Ctx,
    effects: &dyn CoreEffects,
    spawn: &dyn RunnerSpawn,
) -> Result<DrainOutcome, LoopError> {
    if ctx.env.get("PACER_READ_ONLY").is_some_and(|v| v == "1") {
        return Ok(DrainOutcome::default());
    }
    let lease = match begin_blocker(
        &ctx.pacer_home,
        Blocker {
            kind: BlockerKind::Operation,
            id: "queue-drain".into(),
            label: "Queue drain".into(),
        },
    ) {
        Ok(lease) => lease,
        Err(_) => return Ok(DrainOutcome::default()),
    };
    let result = drain_inner(ctx, effects, spawn).await;
    let _ = lease.finish();
    result
}

async fn drain_inner(
    ctx: &Ctx,
    effects: &dyn CoreEffects,
    spawn: &dyn RunnerSpawn,
) -> Result<DrainOutcome, LoopError> {
    // `drainQueue` returns before it reads the strategy when nothing is queued.
    let waiting = TaskStore::open(&ctx.pacer_home)
        .and_then(|mut store| {
            store.list(&TaskFilter {
                states: Some(&["queued"]),
                ..Default::default()
            })
        })
        .map_err(LoopError::store)?;
    if !waiting.iter().any(|task| task.get("queue").is_some()) {
        return Ok(DrainOutcome::default());
    }
    let s = strategy(ctx)?;
    if plugin_decides(&s) {
        let reply = effects.call(json!({"kind": "drain.core"})).await?;
        let spawned = reply["spawned"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        return Ok(DrainOutcome { spawned });
    }
    // The one reader every crate shares: `$PACER_HOME/project-strategies.json`, where
    // only a missing file inherits global routing. An unreadable or invalid file
    // fails a task that still needs its repository resolved (`resolvePolicyRepo`)
    // and throws out of the drain for one that has it (`admitRoute`).
    let projects = read_project_strategies(&ctx.pacer_home);
    let strict = projects
        .as_ref()
        .map(policy_is_strict)
        .map_err(|error| AdmissionError(error.0.clone()));
    let repos: RefCell<HashMap<String, Value>> = RefCell::new(HashMap::new());
    let mut machine_guard = s["execution"]["machine_guard"].clone();
    if machine_guard.is_null() {
        // A legacy fixture may put the guard next to the execution block.
        machine_guard = s["machineGuard"].clone();
    }
    let guard = if machine_guard.is_null() {
        None
    } else {
        Some(machine_guard.clone())
    };
    let spawn_ctx = Ctx::with(
        ctx.home.clone(),
        ctx.pacer_home.clone(),
        ctx.env.clone(),
        ctx.now,
    );
    let mut state =
        AdmissionState::open(&ctx.pacer_home).map_err(|e| LoopError::other(e.to_string()))?;
    let mut errors = Vec::new();
    let spawned = state
        .drain_checked(
            ctx.now,
            DrainOptions {
                paused: false,
                read_only: false,
                policy_plugins: 0,
            },
            |task| repo_preflight(ctx, &strict, &repos, task),
            |task| {
                let repo = repos
                    .borrow()
                    .get(task["id"].as_str().unwrap_or(""))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match &projects {
                    Ok(projects) => queue_preflight(&s, projects, &repo, task),
                    Err(error) => Err(AdmissionError::abort(&error.0)),
                }
            },
            |task| {
                Ok(RouteAdmission::unrestricted(routes(
                    &s,
                    task,
                    guard.clone(),
                )))
            },
            |task| {
                let id = task["id"].as_str().unwrap_or("");
                let lease = format!("queue-drain:{id}");
                match spawn.spawn(&spawn_ctx, id, &lease) {
                    Ok(pid) => Ok(pid),
                    Err(error) => {
                        errors.push(error.to_string());
                        Err(pacer_lifecycle::AdmissionError("spawn failed".into()))
                    }
                }
            },
        )
        .map_err(|e| LoopError::other(e.to_string()))?;
    if let Some(error) = errors.first() {
        // A failed spawn has already been rolled back by `drain_locked`; the
        // loop reports it rather than treating it as a successful drain.
        return Err(LoopError::other(error.clone()));
    }
    Ok(DrainOutcome { spawned })
}

/// A recorder used by `_service-tick` and the Rust unit tests.
pub struct RecordingSpawn {
    pub path: std::path::PathBuf,
}

impl RunnerSpawn for RecordingSpawn {
    fn spawn(&self, _ctx: &Ctx, task_id: &str, _lease: &str) -> Result<Option<u32>, LoopError> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| LoopError::other(e.to_string()))?;
        writeln!(file, "{task_id}").map_err(|e| LoopError::other(e.to_string()))?;
        Ok(Some(std::process::id()))
    }
}

/// Kept for callers that want the effect-handling branch without a concrete spawn.
pub fn effect_only(
    effects: &dyn CoreEffects,
) -> impl Future<Output = Result<Value, pacer_foundation::api::CoreError>> + '_ {
    effects.call(json!({"kind": "drain.core"}))
}

#[allow(dead_code)]
fn unused_arc(_: Arc<dyn CoreEffects>) {}
