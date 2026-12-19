//! The queue drain as a scheduler loop (S1.9a): `drain`, 500 ms, in the intake phase. The drain
//! itself, its routing and its reservation are `pacer_runner::drain`; this file is the host it
//! asks for configuration, status and local guards.
//!
//! Registered for every `serve` with the core off (the TypeScript worker drains while the core
//! runs). The launcher is the production attempt runner, which also gets the supervise loop and
//! startup recovery (R45). A `test-seams` build records launches through [`SeamLauncher`] and
//! starts nothing, unless the home has `.test-launch-real` (S1.9b).
use super::status_loops::StatusParts;
use pacer_config::strategy::load_strategy;
use pacer_foundation::{Ctx, api::CoreError, lock::LockOptions};
use pacer_lifecycle::{
    AdmissionError, AdmissionState, policy::PolicyGate, read_project_strategies,
};
use pacer_routing::machine::{Signals, system_signals};
use pacer_runner::{
    attempt::AttemptRunner,
    drain::{Drain, DrainHost, Launcher, Resolve},
};
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, StopPhase, TickCx, TickReport};
use pacer_status::marks::{read_blocked, read_broken};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

/// The repository lock bound inside a drain tick (design §3.3 lock table).
const REPOS_LOCK: Duration = Duration::from_millis(250);

/// What the drain reads from the service.
pub(super) struct ServeHost {
    parts: StatusParts,
}

impl ServeHost {
    pub(super) fn new(parts: StatusParts) -> Self {
        Self { parts }
    }
}

impl DrainHost for ServeHost {
    fn strategy(&self) -> Result<Value, AdmissionError> {
        load_strategy(&self.parts.ctx.pacer_home).map_err(|e| AdmissionError(e.to_string()))
    }
    fn projects(&self) -> Result<Value, AdmissionError> {
        read_project_strategies(&self.parts.ctx.pacer_home)
    }
    fn providers(&self, ctx: &Ctx, _: &Value) -> Result<Vec<Value>, CoreError> {
        let status = self.parts.handle.block_on(self.parts.cache.get())?;
        let blocked = read_blocked(ctx);
        let broken = read_broken(ctx);
        let mut providers = status["providers"].as_array().cloned().unwrap_or_default();
        for provider in &mut providers {
            let id = provider["id"].as_str().unwrap_or("").to_owned();
            if let Some(mark) = blocked.get(&id) {
                provider["blockedReason"] = mark["reason"].clone();
            }
            if let Some(mark) = broken.get(&id) {
                provider["brokenReason"] = mark["reason"].clone();
            }
        }
        Ok(providers)
    }
    fn resolve_repo(&self, ctx: &Ctx, path: &str, projects: &Value) -> Result<Value, CoreError> {
        pacer_dispatch_ops::policy::policy_repo_with(
            ctx,
            path,
            projects,
            LockOptions {
                timeout: REPOS_LOCK,
                ..LockOptions::default()
            },
        )
    }
    fn executor_exclusion(&self, ctx: &Ctx, strategy: &Value, id: &str) -> Option<String> {
        pacer_dispatch_ops::guards::executor_guard(ctx, strategy, id).map(str::to_owned)
    }
    fn machine_signals(&self) -> Signals {
        if cfg!(feature = "test-seams")
            && let Some(signals) = seam_signals(&self.parts.ctx)
        {
            return signals;
        }
        system_signals()
    }
    fn policy(&self) -> PolicyGate {
        pacer_task_ops::task_delegation_ops::policy_gate(&self.parts.ctx)
    }
    /// `prepareLaunch`: the picked account's usage is read again before the launch.
    fn prepare_launch(&self, ctx: &Ctx, runner: &str) -> Option<Value> {
        let cache = &self.parts.cache;
        let prepared = pacer_dispatch_ops::preview_ops::prepare_launch(cache, ctx, runner);
        self.parts.handle.block_on(prepared)
    }
    fn launch_evidence_current(&self, ctx: &Ctx, prepared: &Value, runner: &str) -> bool {
        pacer_dispatch_ops::preview_ops::launch_evidence_current(ctx, prepared, runner)
    }
    /// The strict launch check: the certificate evidence read from the task store, or why not.
    fn strict_check(
        &self,
        ctx: &Ctx,
        strategy: &Value,
        runner: &str,
        repo: &str,
        conversation: bool,
    ) -> Result<Value, String> {
        if conversation {
            return Err(
                "Native child blocking for conversation launches has not been verified".into(),
            );
        }
        let mut state = AdmissionState::open(&ctx.pacer_home).map_err(|e| e.0)?;
        let db = state.tasks.connection().map_err(|e| e.to_string())?;
        let repo = std::path::Path::new(repo);
        pacer_dispatch_ops::certify::certificate_evidence(ctx, db, strategy, runner, repo)
    }
    fn strict_claude_settings(&self, ctx: &Ctx) -> Option<String> {
        Some(pacer_dispatch_ops::certify::strict_claude_settings(ctx))
    }
    /// `resolveTaskDispatch`: the status as the drain sees it, the engine the strategy names.
    fn dispatch(&self, ctx: &Ctx, request: &Resolve<'_>) -> Result<Value, CoreError> {
        use pacer_dispatch_ops::preview_ops::{LocalBridge, TaskDispatch, task_dispatch};
        let status = self.parts.handle.block_on(self.parts.cache.get())?;
        let mut bridge = LocalBridge { ctx: ctx.clone() };
        self.parts.handle.block_on(task_dispatch(
            ctx,
            TaskDispatch {
                task: request.task,
                work: request.work,
                strategy: request.strategy,
                status,
                tried: request.tried,
                excluded_runners: request.excluded,
                strict: request.strict,
            },
            &mut bridge,
        ))
    }
}

/// A `test-seams` build reads `<pacer home>/.test-machine.json` on every call:
/// `{"pressure": 1|2|4, "load_per_core": 3.5}`, either key optional. The harness writes it, so
/// a running service sees the machine become busy and idle again.
fn seam_signals(ctx: &Ctx) -> Option<Signals> {
    use pacer_routing::machine::Pressure;
    let text = std::fs::read_to_string(ctx.pacer_home.join(".test-machine.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(Signals {
        memory_pressure: value["pressure"].as_i64().and_then(Pressure::from_level),
        load_per_core: value["load_per_core"].as_f64(),
    })
}

/// The `test-seams` launcher (compiled into a release build but unreachable there, because a
/// release build always selects the attempt runner): appends `{id, executor, lease, dir}` to
/// `<pacer home>/.test-launches.jsonl` and starts nothing. `PACER_TEST_LAUNCH=fail` makes it
/// refuse, so the requeue path can be seen.
pub(super) struct SeamLauncher;

impl Launcher for SeamLauncher {
    fn launch(
        &self,
        ctx: &Ctx,
        task: &Value,
        lease: &str,
    ) -> Result<Option<u32>, pacer_runner::drain::LaunchError> {
        use std::io::Write;
        if ctx.env.get("PACER_TEST_LAUNCH").map(String::as_str) == Some("fail")
            || std::env::var("PACER_TEST_LAUNCH").as_deref() == Ok("fail")
            || ctx.pacer_home.join(".test-launch-fails").exists()
        {
            return Err(pacer_runner::drain::LaunchError(
                "launch refused by the test seam".into(),
            ));
        }
        let line = serde_json::json!({"id": task["id"], "executor": task["executor"],
            "lease": lease, "dir": task["run"]["dir"]});
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(ctx.pacer_home.join(".test-launches.jsonl"))
            .map_err(|e| pacer_runner::drain::LaunchError(e.to_string()))?;
        writeln!(file, "{line}").map_err(|e| pacer_runner::drain::LaunchError(e.to_string()))?;
        Ok(None)
    }
}

/// Release builds always run tasks through the attempt runner. A `test-seams` build records
/// launches (`SeamLauncher`) unless `<pacer home>/.test-launch-real` exists, so a scenario that
/// forgets the marker never starts an agent.
fn selects_attempt_runner(seams: bool, marker: bool) -> bool {
    !seams || marker
}

pub(super) fn runner_for(ctx: &Ctx, host: Arc<dyn DrainHost>) -> Option<AttemptRunner> {
    let marker = ctx.pacer_home.join(".test-launch-real").exists();
    if !selects_attempt_runner(cfg!(feature = "test-seams"), marker) {
        return None;
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "pacer".into());
    let mut cfg = pacer_runner::attempt::AttemptConfig::new(exe);
    cfg.version = env!("PACER_BUILD_VERSION").to_owned();
    // A run's end reports to its message thread and starts what waits (S5.6).
    cfg.hooks.messages = Arc::new(pacer_message_turns::MessageTurns { ctx: ctx.clone() });
    Some(AttemptRunner::new(
        ctx.pacer_home.clone(),
        cfg,
        host,
        pacer_exec::login_env::LoginEnv::new(),
    ))
}

/// The drain and, with the attempt runner, the loop that supervises what it started.
pub(super) fn loops(
    ctx: &Ctx,
    parts: StatusParts,
) -> (
    Arc<dyn pacer_runtime::Loop>,
    Option<Arc<dyn pacer_runtime::Loop>>,
) {
    let host = Arc::new(ServeHost::new(parts));
    let runner = runner_for(ctx, host.clone());
    let launcher: Arc<dyn Launcher> = match &runner {
        Some(runner) => Arc::new(runner.clone()),
        None => Arc::new(SeamLauncher),
    };
    let drain = Arc::new(DrainLoop {
        drain: Drain::new(ctx.pacer_home.clone(), host, launcher),
        ctx: ctx.clone(),
        gate: runner.clone(),
    });
    let supervise = runner.map(|runner| {
        Arc::new(SuperviseLoop {
            runner,
            ctx: ctx.clone(),
        }) as Arc<dyn pacer_runtime::Loop>
    });
    (drain, supervise)
}

/// The loop: one tick is one pass of the drain. With the attempt runner, nothing launches
/// before startup recovery has decided every running task (R45).
struct DrainLoop {
    drain: Drain,
    ctx: Ctx,
    gate: Option<AttemptRunner>,
}

impl Loop for DrainLoop {
    fn name(&self) -> LoopName {
        LoopName::new("drain")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_millis(500))
            .deadline(Duration::from_secs(10))
            .phase(StopPhase::Intake)
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        if self.gate.as_ref().is_some_and(|runner| !runner.recovered()) {
            return Ok(TickReport::done());
        }
        match self.drain.tick(&self.ctx.at_now()) {
            // A launch may have freed the way for the next task: tick again at once.
            Ok(report) if !report.launched.is_empty() => Ok(TickReport::again()),
            Ok(_) => Ok(TickReport::done()),
            Err(error) => Err(LoopError::msg(error)),
        }
    }
}

/// The supervise loop (R44): startup recovery on its first tick, then the same decision for any
/// running task nothing tracks, every 2 s.
struct SuperviseLoop {
    runner: AttemptRunner,
    ctx: Ctx,
}

impl Loop for SuperviseLoop {
    fn name(&self) -> LoopName {
        LoopName::new("supervise")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(2))
            .deadline(Duration::from_secs(120))
            .phase(StopPhase::Track)
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let ctx = self.ctx.at_now();
        let report = if self.runner.recovered() {
            self.runner.supervise(&ctx)
        } else {
            self.runner.recover(&ctx)
        };
        let moved = report.attached.len()
            + report.settled.len()
            + report.relaunched.len()
            + report.requeued.len()
            + report.stopped.len();
        if moved > 0 || !report.kept.is_empty() {
            eprintln!(
                "pacer: supervise: attached {:?} settled {:?} relaunched {:?} requeued {:?} stopped {:?} kept {:?}",
                report.attached,
                report.settled,
                report.relaunched,
                report.requeued,
                report.stopped,
                report.kept
            );
        }
        Ok(TickReport::done())
    }
}

#[cfg(test)]
#[path = "tests/drain_loop.rs"]
mod tests;
