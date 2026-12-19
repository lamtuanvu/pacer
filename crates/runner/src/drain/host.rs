//! What the drain asks of its host, so this crate keeps its layer: configuration, repository
//! identity, provider status, local guards and the policy hooks arrive as trait objects from
//! the service (design §3.1, CRATE-4).
use pacer_foundation::{Ctx, api::CoreError};
use pacer_lifecycle::{AdmissionError, policy::PolicyGate};
use pacer_routing::{
    machine::Signals,
    support::{HostRunner, LocalHost},
};
use serde_json::Value;

/// One managed task's own resolve (`resolveTaskDispatch`): what the host asks the decision engine.
pub struct Resolve<'a> {
    pub task: &'a Value,
    /// The task's work node (`options`, `rootId`).
    pub work: &'a Value,
    pub strategy: &'a Value,
    /// Dispatch candidate ids this task already ran.
    pub tried: &'a [String],
    /// Runners the tool needs and route policy removed.
    pub excluded: &'a [String],
    /// Judge the runners by native-control enforcement (strict work).
    pub strict: bool,
}

/// Everything the drain reads that does not live in the task store.
pub trait DrainHost: Send + Sync {
    /// The strategy as it is on disk now.
    fn strategy(&self) -> Result<Value, AdmissionError>;
    /// `project-strategies.json`, validated.
    fn projects(&self) -> Result<Value, AdmissionError>;
    /// The status provider rows for `strategy`, with the host's blocked and broken marks merged
    /// (`blockedReason`, `brokenReason`). An error leaves every task as it is until the next tick.
    fn providers(&self, ctx: &Ctx, strategy: &Value) -> Result<Vec<Value>, CoreError>;
    /// `resolvePolicyRepo`: the repository of `path`, registered, with its identity `key`. The
    /// host takes the `repos` lock with the drain's 250 ms bound.
    fn resolve_repo(&self, ctx: &Ctx, path: &str, projects: &Value) -> Result<Value, CoreError>;
    /// `executorExclusion`: why a runner is held back by local state alone (blocked by the
    /// user, exhausted), read again under the slots lock.
    fn executor_exclusion(&self, ctx: &Ctx, strategy: &Value, id: &str) -> Option<String>;
    /// The machine signals the local guard reads.
    fn machine_signals(&self) -> Signals;
    /// The route policy gate.
    fn policy(&self) -> PolicyGate;
    /// Host and driver support; the local host unless a build has remote runners.
    fn hosts(&self) -> &dyn HostRunner {
        &LocalHost
    }
    /// `resolveTaskDispatch`: the preview of a managed task, with the decision engine the strategy
    /// names (a plugin or the ladder) and the status as it is now. The reply is a
    /// `DispatchPreview`. The default host has no engine.
    fn dispatch(&self, _: &Ctx, _: &Resolve<'_>) -> Result<Value, CoreError> {
        Err(CoreError::new(
            pacer_foundation::api::Code::Unavailable,
            "this host has no dispatch decision engine",
        ))
    }
    /// `prepareLaunch`: refresh the usage of the picked runner's account and answer what the
    /// status says now: `{state (eligible, uncertain or ineligible), eligible (the runners that
    /// are), revision, validUntil, scope}`. `None` when this host has no status to refresh.
    fn prepare_launch(&self, _: &Ctx, _: &str) -> Option<Value> {
        None
    }
    /// `launchEvidenceCurrent`: what `prepare_launch` read still holds, from local state alone.
    fn launch_evidence_current(&self, _: &Ctx, _: &Value, _: &str) -> bool {
        true
    }
    /// The strict launch check (`enforcementExclusion` then `certificateEvidence`, `runner.ts`
    /// `:921`): the certificate evidence of `runner` in `repo`, or why it cannot run strict work
    /// now. Fails closed: a host that cannot read certificates refuses every strict launch.
    fn strict_check(&self, _: &Ctx, _: &Value, _: &str, _: &str, _: bool) -> Result<Value, String> {
        Err("Native subagent control is unverified".into())
    }
    /// The settings file `strictClaudeLaunch` adds to a Claude launch. `None` when this host
    /// cannot name the guard, which refuses the launch.
    fn strict_claude_settings(&self, _: &Ctx) -> Option<String> {
        None
    }
    /// The task kind routing ranks for (`taskKind` hook): the classifier's answer for a task
    /// with no kind, the tagged kind otherwise.
    fn task_kind(&self, ctx: &Ctx, strategy: &Value, task: &Value) -> Option<String> {
        super::classify::task_kind(ctx, strategy, task)
    }
    /// The runners the `filterExecutors` hook leaves of `ranked`, in their order.
    fn filter_executors(
        &self,
        ctx: &Ctx,
        strategy: &Value,
        task: &Value,
        ranked: &[String],
    ) -> Vec<String> {
        super::classify::filter_executors(ctx, strategy, task, ranked)
    }
}

/// Why starting the attempt failed. The task is queued again with its wait intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError(pub String);

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The attempt side of the drain (S1.9b). Called after the reservation (write-ahead step 1)
/// committed and the task's desktop lease is marked as launching, with no lock held.
pub trait Launcher: Send + Sync {
    /// Starts the attempt of the reserved task `task` (`state: running`, `run.state:
    /// reserved`). `lease` is the desktop work lease the attempt process claims. Returns the
    /// wrapper's pid when it is known.
    fn launch(&self, ctx: &Ctx, task: &Value, lease: &str) -> Result<Option<u32>, LaunchError>;
}

/// Why a drain tick stopped before it finished. Held and refused tasks are not errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DrainError {
    /// The store, a lock or a lease failed.
    #[error("{0}")]
    Store(String),
    /// The launcher failed; the task is queued again.
    #[error("launching {task} failed: {message}")]
    Launch { task: String, message: String },
}

impl From<AdmissionError> for DrainError {
    fn from(error: AdmissionError) -> Self {
        Self::Store(error.0)
    }
}

impl From<rusqlite::Error> for DrainError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

impl From<pacer_store::StoreError> for DrainError {
    fn from(error: pacer_store::StoreError) -> Self {
        Self::Store(error.to_string())
    }
}
