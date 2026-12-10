//! The queue drain as a scheduler loop (S1.9a): `drain`, 500 ms, in the intake phase. The drain
//! itself, its routing and its reservation are `pacer_runner::drain`; this file is the host it
//! asks for configuration, status and local guards.
//!
//! Registered only with the core off (the TypeScript worker drains while the core runs) and only
//! where an attempt launcher exists. The production launcher is the attempt runner (S1.9b); a
//! `test-seams` build launches through [`SeamLauncher`], which records the launch and starts
//! nothing, so the drain can be exercised black-box.
use super::status_loops::StatusParts;
use pacer_config::strategy::load_strategy;
use pacer_foundation::{Ctx, api::CoreError, lock::LockOptions};
use pacer_lifecycle::{AdmissionError, policy::PolicyGate, read_project_strategies};
use pacer_routing::machine::{Signals, system_signals};
use pacer_runner::drain::{Drain, DrainHost, Launcher};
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
        #[cfg(feature = "test-seams")]
        if let Some(signals) = seam_signals(&self.parts.ctx) {
            return signals;
        }
        system_signals()
    }
    fn policy(&self) -> PolicyGate {
        pacer_task_ops::task_delegation_ops::policy_gate(&self.parts.ctx)
    }
}

/// A `test-seams` build reads `<pacer home>/.test-machine.json` on every call:
/// `{"pressure": 1|2|4, "load_per_core": 3.5}`, either key optional. The harness writes it, so
/// a running service sees the machine become busy and idle again.
#[cfg(feature = "test-seams")]
fn seam_signals(ctx: &Ctx) -> Option<Signals> {
    use pacer_routing::machine::Pressure;
    let text = std::fs::read_to_string(ctx.pacer_home.join(".test-machine.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(Signals {
        memory_pressure: value["pressure"].as_i64().and_then(Pressure::from_level),
        load_per_core: value["load_per_core"].as_f64(),
    })
}

/// The `test-seams` launcher: appends `{id, executor, lease, dir}` to
/// `<pacer home>/.test-launches.jsonl` and starts nothing. `PACER_TEST_LAUNCH=fail` makes it
/// refuse, so the requeue path can be seen.
#[cfg(feature = "test-seams")]
pub(super) struct SeamLauncher;

#[cfg(feature = "test-seams")]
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

/// The production launcher: the attempt runner over this service's own executable. A
/// `test-seams` build with `<pacer home>/.test-launch-record` present records launches instead.
pub(super) fn launcher_for(ctx: &Ctx, host: Arc<dyn DrainHost>) -> Arc<dyn Launcher> {
    #[cfg(feature = "test-seams")]
    if ctx.pacer_home.join(".test-launch-record").exists() {
        return Arc::new(SeamLauncher);
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "pacer".into());
    Arc::new(pacer_runner::attempt::AttemptRunner::new(
        ctx.pacer_home.clone(),
        pacer_runner::attempt::AttemptConfig { exe },
        host,
        pacer_exec::login_env::LoginEnv::new(),
    ))
}

/// The loop: one tick is one pass of the drain.
pub(super) struct DrainLoop {
    drain: Drain,
    ctx: Ctx,
}

impl DrainLoop {
    pub(super) fn new(
        parts: StatusParts,
        launcher: impl FnOnce(Arc<dyn DrainHost>) -> Arc<dyn Launcher>,
    ) -> Self {
        let ctx = parts.ctx.clone();
        let host = Arc::new(ServeHost::new(parts));
        let launcher = launcher(host.clone());
        Self {
            drain: Drain::new(ctx.pacer_home.clone(), host, launcher),
            ctx,
        }
    }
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
        match self.drain.tick(&self.ctx.at_now()) {
            // A launch may have freed the way for the next task: tick again at once.
            Ok(report) if !report.launched.is_empty() => Ok(TickReport::again()),
            Ok(_) => Ok(TickReport::done()),
            Err(error) => Err(LoopError::msg(error)),
        }
    }
}
