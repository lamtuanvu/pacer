//! Queue drain in Rust.
//!
//! When no policy plugin and no classifier hook can decide a route, the queue is
//! drained natively through `pacer_lifecycle::drain` (`drainQueue`'s local path).
//! Otherwise the whole decision is sent to Core as `drain.core`: the plugin
//! authority stays in Core until B0c (see `docs/testing/m2-ledger.md`).

use crate::{CoreEffects, LoopError};
use pacer_foundation::{Ctx, fsutil};
use pacer_lifecycle::{
    AdmissionState, DrainOptions, DrainRoute, RouteAdmission, SlotLimits, queue_preflight,
    resolve_runner,
};
use pacer_plugin_host::{Blocker, BlockerKind, begin_blocker};
use serde_json::{Value, json};
use std::sync::Arc;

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

fn strategy(ctx: &Ctx) -> Value {
    for path in [
        ctx.pacer_home.join("strategy.yaml"),
        ctx.pacer_home.join("strategy.json"),
        ctx.home.join("strategy.yaml"),
    ] {
        if let Some(value) = fsutil::read_json::<Value>(&path) {
            return value;
        }
    }
    json!({})
}

/// Counts enabled installed plugins that contribute a policy decision. This is
/// `policySummary(ctx).plugins` in `src/plugins/policy.ts`, enough to decide
/// whether Rust may drain on its own.
fn plugin_decides(ctx: &Ctx) -> bool {
    let plugin_config: Value = strategy(ctx).get("plugins").cloned().unwrap_or(Value::Null);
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
    let s = strategy(ctx);
    if plugin_decides(ctx) {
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
    let projects =
        fsutil::read_json::<Value>(&ctx.pacer_home.join("state/project-strategies.json"))
            .unwrap_or_else(|| json!({"version":1,"projects":{}}));
    let empty_repo = json!({});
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
            |task| queue_preflight(&s, &projects, &empty_repo, task),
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
