//! The supervision service loop.
//!
//! Port of `superviseTasks` / `superviseTaskRecord` (`src/tasks/api.ts`). The
//! native branches settle pre-launch stops, dead runs, relaunch throttles,
//! handover gaps and never-started runners under the shared `task-<id>` lock.
//! Provider stops, live-worker reaping and agent-session checks still need
//! Core's plugin authority and go through `/_internal/loop-effects`.

use crate::{
    CoreEffects, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag, runner_spawn, tick_once,
};
use pacer_foundation::Ctx;
use pacer_plugin_host::{Blocker, BlockerKind, begin_blocker};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Value, json};
use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
const RELAUNCH_THROTTLE: f64 = 60.0;
const NEVER_STARTED_AFTER: f64 = 600.0;
const HANDOVER_WINDOW: f64 = 86_400.0;

/// Supervise active tasks natively. Cadence matches the TypeScript supervision
/// worker: 10 s + 0–2 s jitter, sleeping before the first sweep.
pub struct Supervise {
    pub effects: Arc<dyn CoreEffects>,
    pub self_command: Vec<String>,
    last_reconcile: Mutex<f64>,
}

impl Supervise {
    pub fn new(effects: Arc<dyn CoreEffects>, self_command: Vec<String>) -> Self {
        Self {
            effects,
            self_command,
            last_reconcile: Mutex::new(0.0),
        }
    }

    fn reconcile(&self, ctx: &Ctx, store: &mut TaskStore) {
        let mut last = lock(&self.last_reconcile);
        if ctx.now - *last < RECONCILE_INTERVAL.as_secs_f64() {
            return;
        }
        *last = ctx.now;
        if let Err(error) = store.reconcile_json() {
            eprintln!("pacer: service task reconcile failed: {error}");
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    #[allow(clippy::unwrap_used)]
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn text<'a>(task: &'a Value, key: &str) -> Option<&'a str> {
    task.get(key).and_then(Value::as_str)
}

fn number(task: &Value, key: &str) -> Option<f64> {
    task.get(key).and_then(Value::as_f64)
}

fn is_terminal(task: &Value) -> bool {
    matches!(
        text(task, "state"),
        Some("done" | "partial" | "failed" | "limit" | "stopped" | "needs_input")
    )
}

/// POSIX `kill(pid, 0)`. A process we may not signal still counts as alive.
fn alive(pid: Option<&Value>) -> bool {
    let Some(pid) = pid.and_then(Value::as_i64) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    use nix::sys::signal::kill;
    match kill(nix::unistd::Pid::from_raw(pid as i32), None) {
        Ok(()) => true,
        Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

fn read_number(path: &Path) -> Option<i64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The liveness subset of `src/supervisor/run.ts:readRunLiveness`. A live PID
/// alone is not enough: a recycled PID must not make an old run look alive, so
/// the wrapper's command line has to name `run.sh` or `_session <dir>`.
fn run_liveness(dir: &Path) -> (bool, Option<i64>) {
    let exit = read_number(&dir.join("exit"));
    if exit.is_some() {
        return (false, exit);
    }
    let Some(pid) = read_number(&dir.join("pid")) else {
        return (false, None);
    };
    if !alive(Some(&json!(pid))) {
        return (false, None);
    }
    let command = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default();
    let live = command.contains(&dir.join("run.sh").to_string_lossy().into_owned())
        || command.ends_with(&format!("_session {}", dir.display()));
    (live, None)
}

fn selected(ctx: &Ctx, store: &mut TaskStore) -> Result<Vec<Value>, LoopError> {
    let active = store
        .list(&TaskFilter {
            states: Some(&["queued", "running"]),
            ..Default::default()
        })
        .map_err(LoopError::store)?;
    let gaps = store
        .list(&TaskFilter {
            states: Some(&["stopped"]),
            updated_since: Some(ctx.now - HANDOVER_WINDOW),
            ..Default::default()
        })
        .map_err(LoopError::store)?
        .into_iter()
        .filter(|task| {
            task.pointer("/handover/state").and_then(Value::as_str) == Some("handed-over")
        })
        .collect::<Vec<_>>();
    Ok(active
        .into_iter()
        .chain(gaps)
        .filter(|task| {
            if text(task, "kind") == Some("workflow-root") {
                return false;
            }
            if task.pointer("/run/host").is_some() {
                return false;
            }
            let stop_pending = task.get("stopPending").is_some();
            if task.get("runnerPid").is_some_and(|pid| alive(Some(pid))) && !stop_pending {
                return false;
            }
            if text(task, "state") == Some("queued")
                && task.get("worktreeIntent").is_none()
                && task.get("runClaim").is_none()
                && task.pointer("/baseFetchIntent/sha").is_none()
                && task.get("remotePrepareIntent").is_none()
            {
                return false;
            }
            true
        })
        .collect())
}

fn revision(task: &Value) -> i64 {
    task.get("rev").and_then(Value::as_i64).unwrap_or(1)
}

/// Port of `isRecordedStopPending` (`src/tasks/recorded-stop-pending.ts`). A
/// stop whose attempt is already on the record must stay with Core's settlement
/// so a held root's report and conversation end reason survive.
fn recorded_stop_pending(task: &Value) -> bool {
    if text(task, "state") != Some("running") || task.get("stopPending").is_none() {
        return false;
    }
    let attempts = task
        .get("attempts")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let pending = task
        .pointer("/stopPending/attempt")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as usize;
    if pending > attempts {
        return false;
    }
    if let Some(run) = task.get("run")
        && run.get("attempt").and_then(Value::as_f64).unwrap_or(0.0) as usize > attempts
    {
        return false;
    }
    !alive(task.get("runnerPid")) && !alive(task.get("childPid"))
}

fn remove_fields(task: &mut Value, keys: &[&str]) {
    if let Some(object) = task.as_object_mut() {
        for key in keys {
            object.remove(*key);
        }
    }
}

/// Settle a task that never got an executor off the ground. The CAS on the
/// selected revision is the same re-validation TypeScript does inside
/// `withTaskLock`: a concurrent stop/start makes us abandon the decision.
fn settle(
    ctx: &Ctx,
    store: &mut TaskStore,
    selected: &Value,
    state: &str,
    report: &str,
) -> Result<(), LoopError> {
    let id = match text(selected, "id") {
        Some(id) => id,
        None => return Ok(()),
    };
    match store.update(id, revision(selected), ctx.now, |task| {
        if is_terminal(task) || text(task, "state") != text(selected, "state") {
            return;
        }
        task["state"] = json!(state);
        let executor = task
            .get("attempts")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
            .and_then(|a| a.get("executor"))
            .cloned()
            .unwrap_or_else(|| task.get("executor").cloned().unwrap_or(Value::Null));
        task["result"] = json!({
            "status": state, "executor": executor, "model": Value::Null, "files": "",
            "report": report, "backend": "direct",
        });
    }) {
        Ok(_) | Err(pacer_store::StoreError::Conflict) => Ok(()),
        Err(error) => Err(LoopError::store(error)),
    }
}

/// Settle a pre-launch stop: TypeScript also clears the stop intent and the
/// launch/run bookkeeping, so the settled record carries no pending fields.
fn settle_prelaunch(
    ctx: &Ctx,
    store: &mut TaskStore,
    selected: &Value,
    state: &str,
    report: &str,
) -> Result<(), LoopError> {
    let id = match text(selected, "id") {
        Some(id) => id,
        None => return Ok(()),
    };
    match store.update(id, revision(selected), ctx.now, |task| {
        if is_terminal(task)
            || text(task, "state") != Some("running")
            || task.get("stopPending").is_none()
            || task.get("executorProvider").is_none()
        {
            return;
        }
        let had_run = task.get("run").is_some();
        remove_fields(task, &["stopPending", "runClaim"]);
        if had_run {
            remove_fields(task, &["run", "runnerPid"]);
        }
        task["state"] = json!(state);
        task["result"] = json!({
            "status": state,
            "executor": task.get("executor").cloned().unwrap_or(Value::Null),
            "model": Value::Null, "files": "", "report": report, "backend": "direct",
        });
    }) {
        Ok(_) | Err(pacer_store::StoreError::Conflict) => Ok(()),
        Err(error) => Err(LoopError::store(error)),
    }
}

/// Port of `recordStoppedHandover` (`src/tasks/api.ts`): a stopped handover
/// with no live replacement records the attempt from the run's evidence and
/// clears the bookkeeping the old runner skipped.
fn record_stopped_handover(
    ctx: &Ctx,
    store: &mut TaskStore,
    selected: &Value,
    exit: Option<i64>,
) -> Result<(), LoopError> {
    let id = match text(selected, "id") {
        Some(id) => id,
        None => return Ok(()),
    };
    let Some(run) = selected.get("run") else {
        return Ok(());
    };
    let dir = text(run, "dir").unwrap_or("");
    let attempt = number(run, "attempt").unwrap_or(0.0) as usize;
    match store.update(id, revision(selected), ctx.now, |task| {
        if text(task, "state") != Some("stopped")
            || task.pointer("/handover/state").and_then(Value::as_str) != Some("handed-over")
            || text(task.pointer("/run").unwrap_or(&Value::Null), "dir") != Some(dir)
            || task
                .get("attempts")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
                >= attempt
        {
            return;
        }
        let started_at = task
            .get("attemptStartedAt")
            .cloned()
            .unwrap_or_else(|| run.get("startedAt").cloned().unwrap_or(Value::Null));
        if let Some(a) = task["attempts"].as_array_mut() {
            a.push(json!({
                "executor": run.get("executor").cloned().unwrap_or(Value::Null),
                "model": Value::Null,
                "startedAt": started_at,
                "endedAt": ctx.now,
                "exitCode": exit.unwrap_or(143),
                "timedOut": false, "limitHit": false,
                "log": run.get("logFile").cloned().unwrap_or(Value::Null),
            }))
        }
        let report = match exit {
            Some(exit) => format!("Stopped during a runner handover; the run exited with {exit}."),
            None => {
                "Stopped during a runner handover; the run ended without an exit record.".to_owned()
            }
        };
        task["result"] = json!({
            "status": "stopped",
            "executor": run.get("executor").cloned().unwrap_or(Value::Null),
            "model": Value::Null, "files": "", "report": report, "backend": "direct",
        });
        remove_fields(
            task,
            &[
                "handover",
                "runnerPid",
                "childPid",
                "childIdentity",
                "pendingAttempt",
            ],
        );
    }) {
        Ok(_) | Err(pacer_store::StoreError::Conflict) => Ok(()),
        Err(error) => Err(LoopError::store(error)),
    }
}

/// Record a replacement spawn and launch its detached runner, only if the
/// selected revision still wins the CAS.
async fn relaunch(
    ctx: &Ctx,
    self_command: &[String],
    store: &mut TaskStore,
    selected: &Value,
) -> Result<(), LoopError> {
    let id = match text(selected, "id") {
        Some(id) => id,
        None => return Ok(()),
    };
    // Allocate the lease first, as TypeScript does: a refused lease must not
    // leave a replacement marker that would throttle the next tick for 60 s.
    let lease = match begin_blocker(
        &ctx.pacer_home,
        Blocker {
            kind: BlockerKind::Task,
            id: id.to_owned(),
            label: format!("Recovering task {id}"),
        },
    ) {
        Ok(lease) => lease,
        Err(error) => {
            eprintln!("pacer: service task {id} recovery lease refused: {error}");
            return Ok(());
        }
    };
    match store.update(id, revision(selected), ctx.now, |task| {
        task["resumeSpawnedAt"] = json!(ctx.now);
        if task.pointer("/handover/state").and_then(Value::as_str) == Some("handed-over")
            && task.pointer("/handover/replacementAt").is_none()
        {
            task["handover"]["replacementAt"] = json!(ctx.now);
        }
    }) {
        Ok(_) => {}
        Err(pacer_store::StoreError::Conflict) => {
            let _ = lease.finish();
            return Ok(());
        }
        Err(error) => {
            let _ = lease.finish();
            return Err(LoopError::store(error));
        }
    };
    if let Err(error) = runner_spawn::launch(ctx, self_command, id, lease.id()).await {
        eprintln!("pacer: service task {id} runner relaunch failed: {error}");
    }
    Ok(())
}

async fn supervise_record(
    supervise: &Supervise,
    ctx: &Ctx,
    store: &mut TaskStore,
    task: &Value,
    stop: &StopFlag,
) -> Result<(), LoopError> {
    let id = match text(task, "id") {
        Some(id) => id,
        None => return Ok(()),
    };
    let state = text(task, "state").unwrap_or("");
    if !matches!(state, "queued" | "running")
        && !(state == "stopped"
            && task.pointer("/handover/state").and_then(Value::as_str) == Some("handed-over"))
    {
        return Ok(());
    }

    let run = task.get("run");
    let stop_pending = task.get("stopPending");
    let executor_provider = text(task, "executorProvider");

    let run_dir = run.and_then(|r| text(r, "dir")).map(PathBuf::from);

    // (a) A pre-launch stop settles natively unless the attempt is already on
    // the record; recorded stops go to Core so a held root's report survives.
    let no_launch_evidence = task.get("startIntent").is_none()
        && task.get("childPid").is_none()
        && run_dir
            .as_ref()
            .is_none_or(|dir| !dir.join("pid").exists() && !dir.join("exit").exists());
    if state == "running"
        && executor_provider.is_some()
        && stop_pending.is_some()
        && run.is_some()
        && no_launch_evidence
        && !recorded_stop_pending(task)
    {
        let deadline =
            task.pointer("/stopPending/reason").and_then(Value::as_str) == Some("deadline");
        settle_prelaunch(
            ctx,
            store,
            task,
            if deadline { "failed" } else { "stopped" },
            if deadline {
                "executor deadline reached before launch"
            } else {
                "stopped before an executor ran"
            },
        )?;
        return Ok(());
    }

    // A stop with no run dir at all is the same pre-launch settlement. A recorded
    // stop is still delegated to Core.
    if state == "running"
        && executor_provider.is_some()
        && stop_pending.is_some()
        && run.is_none()
        && task.get("childPid").is_none()
        && !alive(task.get("runnerPid"))
        && !recorded_stop_pending(task)
    {
        let deadline =
            task.pointer("/stopPending/reason").and_then(Value::as_str) == Some("deadline");
        settle_prelaunch(
            ctx,
            store,
            task,
            if deadline { "failed" } else { "stopped" },
            if deadline {
                "executor deadline reached before launch"
            } else {
                "stopped before an executor ran"
            },
        )?;
        return Ok(());
    }

    // (b)/(c) An executor-provider stop needs Core's one-use grant. A recorded
    // stop (attempt already on the record) must also go to Core, even with no
    // run dir: its held-root settlement and conversation end reason live there.
    if state == "running"
        && executor_provider.is_some()
        && stop_pending.is_some()
        && (run.is_some() || recorded_stop_pending(task))
    {
        let result = supervise
            .effects
            .call(json!({"kind":"supervise.stop-reconcile","id":id}))
            .await?;
        let _ = result;
        return Ok(());
    }

    // (d) Dead run, prepared owned run and handover gap.
    let attempts = task
        .get("attempts")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let run_attempt = run.and_then(|r| number(r, "attempt")).unwrap_or(0.0);
    let current = run.is_some() && run_attempt > attempts as f64;
    let dead_run =
        matches!(state, "running" | "stopped") && current && !alive(task.get("runnerPid"));
    let prepared_owned_run = state == "running"
        && executor_provider == Some("pacer-exec-direct")
        && run.is_none()
        && stop_pending.is_none()
        && !alive(task.get("runnerPid"))
        && (task.get("worktreeIntent").is_some()
            || task.get("runClaim").is_some()
            || task.pointer("/baseFetchIntent/sha").is_some()
            || task.get("remotePrepareIntent").is_some());
    let (run_live, run_exit) = run_dir
        .as_ref()
        .map(|dir| run_liveness(dir))
        .unwrap_or((false, None));
    let handed_over =
        task.pointer("/handover/state").and_then(Value::as_str) == Some("handed-over");
    let first_replacement = handed_over && task.pointer("/handover/replacementAt").is_none();
    let resume_due =
        number(task, "resumeSpawnedAt").is_none_or(|at| ctx.now - at >= RELAUNCH_THROTTLE);

    if state == "stopped" && handed_over {
        if !dead_run {
            return Ok(());
        }
        let replacement_at = task["handover"]["replacementAt"].as_f64();
        if replacement_at.is_none() && run_live {
            return relaunch(ctx, &supervise.self_command, store, task).await;
        }
        if replacement_at.is_none() || ctx.now - replacement_at.unwrap_or(0.0) >= RELAUNCH_THROTTLE
        {
            return record_stopped_handover(ctx, store, task, run_exit);
        }
        return Ok(());
    }

    if (prepared_owned_run || dead_run) && (run_live || prepared_owned_run) {
        if first_replacement || resume_due {
            return relaunch(ctx, &supervise.self_command, store, task).await;
        }
        return Ok(());
    }

    let never_started = task.get("queue").is_none()
        && matches!(state, "queued" | "running")
        && task.get("attemptStartedAt").is_none()
        && attempts == 0
        && !alive(task.get("runnerPid"))
        && ctx.now - number(task, "createdAt").unwrap_or(ctx.now) > NEVER_STARTED_AFTER;
    if never_started {
        return settle(ctx, store, task, "failed", "the pacer runner never started");
    }
    if state == "running"
        && (attempts > 0
            || task.get("attemptStartedAt").is_some()
            || ctx.now - number(task, "createdAt").unwrap_or(ctx.now) > NEVER_STARTED_AFTER)
        && !alive(task.get("runnerPid"))
    {
        return settle(
            ctx,
            store,
            task,
            "failed",
            "the pacer runner exited unexpectedly",
        );
    }
    let _ = stop;
    Ok(())
}

async fn machine_waits(ctx: &Ctx, store: &mut TaskStore) -> Result<(), LoopError> {
    let held = store
        .list(&TaskFilter {
            states: Some(&["queued"]),
            ..Default::default()
        })
        .map_err(LoopError::store)?
        .into_iter()
        .filter(|task| {
            matches!(
                task.pointer("/queue/reason").and_then(Value::as_str),
                Some("machine_memory_pressure" | "machine_load")
            )
        })
        .collect::<Vec<_>>();
    if held.is_empty() {
        return Ok(());
    }
    // A full drain is owned by B1.2. Until then the Rust loop leaves machine
    // waits to the pump's regular drain and only keeps the selection alive.
    let _ = ctx;
    Ok(())
}

impl ServiceLoop for Supervise {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Supervise,
            first_delay: Duration::from_secs(10),
            every: Duration::from_secs(10),
            jitter: Duration::from_secs(2),
        }
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        Box::pin(async move {
            let mut store = TaskStore::open(&ctx.pacer_home).map_err(LoopError::store)?;
            self.reconcile(ctx, &mut store);
            let tasks = selected(ctx, &mut store)?;
            for task in tasks {
                tokio::task::yield_now().await;
                if stop.stopped() {
                    return Ok(());
                }
                if let Err(error) = supervise_record(self, ctx, &mut store, &task, stop).await {
                    eprintln!("pacer: service supervision failed: {error}");
                }
            }
            if stop.stopped() {
                return Ok(());
            }
            if let Err(error) = self
                .effects
                .call(json!({"kind":"supervise.live-workers"}))
                .await
            {
                eprintln!("pacer: service supervision failed: {error}");
            }
            machine_waits(ctx, &mut store).await?;
            if stop.stopped() {
                return Ok(());
            }
            if let Err(error) = self
                .effects
                .call(json!({"kind":"supervise.agent-session-checks"}))
                .await
            {
                eprintln!("pacer: service supervision failed: {error}");
            }
            Ok(())
        })
    }
}

/// Run one supervision pass for `_service-tick` and the parity harness.
pub async fn tick(
    ctx: &Ctx,
    effects: Arc<dyn CoreEffects>,
    self_command: Vec<String>,
) -> Result<(), LoopError> {
    let supervise = Supervise::new(effects, self_command);
    tick_once(&supervise, ctx).await
}

/// A `CoreEffects` that refuses every call, for one-shot ticks without a Core.
pub struct NoCoreEffects;

impl CoreEffects for NoCoreEffects {
    fn call<'a>(
        &'a self,
        _request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, pacer_foundation::api::CoreError>> + Send + 'a>>
    {
        Box::pin(async {
            Err(pacer_foundation::api::CoreError::new(
                pacer_foundation::api::Code::PluginUnavailable,
                "no Core for loop effects",
            ))
        })
    }
}

/// A tiny in-memory effects recorder for Rust unit tests.
pub struct RecordingEffects {
    pub calls: Mutex<Vec<Value>>,
}

impl RecordingEffects {
    pub fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl Default for RecordingEffects {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreEffects for RecordingEffects {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, pacer_foundation::api::CoreError>> + Send + 'a>>
    {
        lock(&self.calls).push(request);
        Box::pin(async { Ok(json!({})) })
    }
}

/// Kept for the health path used by the parity harness.
pub fn health_path(pacer_home: &Path) -> PathBuf {
    pacer_home.join("state/service-loops.json")
}
