//! Extension points of the core loop.
//!
//! Later steps (workflow, messaging, assistant) plug into the core loop
//! through the traits here, so they never edit the core-loop crates. Every
//! trait has a no-op default (`Noop*`), and [`Hooks`] bundles one
//! `Arc<dyn ...>` per point.
//!
//! Pure reads (`is_workflow_executor_task`, `pin_planner`, `planner_eligible`,
//! `needs_run_branch_merge`, `review_hold`, `hidden`, `visible`, `authorize`,
//! `can_read_run`) are synchronous and must be quick. Hooks that do work
//! (`merge_on_accept`, `on_run_ended`, `start_turn_if_idle`, grant revocation
//! is sync bookkeeping) return a [`HookFuture`], so an implementation can run
//! git or start a turn without blocking the scheduler.
//!
//! Each point holds one implementation. A second user of a point needs a
//! composite; [`Hooks::notify_run_ended`] is the hand-written one for run end.
//!
//! This crate has no dependencies, in particular none on the process layer or
//! the driver crate. The permission profile and MCP injection types in
//! [`profile`] live here so the driver trait (`pacer-exec`) and the drivers
//! can consume them. They may move to the driver crate when it lands.

pub mod profile;
pub mod workflow;

use std::sync::Arc;

pub use profile::{
    AskIsolation, AskProfile, DriverLaunch, LaunchMode, McpServerSpec, PermissionProfile,
    ProfileError, SecretEnv,
};
pub use workflow::{
    CallerRef, CleanupHoldsHook, DrainHook, GrantDecision, GrantHook, GrantTarget, HoldAction,
    HookFuture, IssuedGrant, ListFilterHook, MergeOutcome, NoopCleanupHolds, NoopDrain, NoopGrant,
    NoopListFilter, NoopReview, NoopRunEnd, NoopRunner, PlannerPin, ReviewHook, RunEnd, RunEndHook,
    RunGrantRequest, RunnerHook, TaskRef, TerminalState, WaitReason, resolve_grant,
};

/// Options for starting a message turn (TS `startTurnIfIdle` options).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnOpts {
    pub automatic: bool,
    pub replay: bool,
    pub executor: Option<String>,
    pub guard: bool,
}

/// What `start_turn_if_idle` did (TS `Delivery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    TurnStarted,
    Queued,
    Pull,
    Held,
    Closed,
    Cap,
    LiveUnavailable,
    NoSession,
    Live,
}

/// Message-turn hooks for the messaging area (S5.6).
pub trait MessageTurnHooks: Send + Sync {
    /// A run ended; messaging reports it to its thread. Runs before the core
    /// auto-cleans the task and drains the queue; its failure is logged and
    /// swallowed by the caller, so it returns nothing.
    fn on_run_ended<'a>(&'a self, _end: &'a RunEnd) -> HookFuture<'a, ()> {
        Box::pin(async {})
    }
    /// The task layer wants a message turn started for this task if its
    /// thread is idle (restart work for a turn).
    fn start_turn_if_idle<'a>(
        &'a self,
        _task: &'a TaskRef,
        _opts: &'a TurnOpts,
    ) -> HookFuture<'a, Delivery> {
        Box::pin(async { Delivery::NoSession })
    }
}

/// Default: messaging absent, nothing happens.
pub struct NoopMessageTurns;
impl MessageTurnHooks for NoopMessageTurns {}

/// Every extension point the core loop calls.
#[derive(Clone)]
pub struct Hooks {
    pub drain: Arc<dyn DrainHook>,
    pub runner: Arc<dyn RunnerHook>,
    pub review: Arc<dyn ReviewHook>,
    pub cleanup_holds: Arc<dyn CleanupHoldsHook>,
    pub list_filter: Arc<dyn ListFilterHook>,
    pub grants: Arc<dyn GrantHook>,
    pub run_end: Arc<dyn RunEndHook>,
    pub messages: Arc<dyn MessageTurnHooks>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks").finish_non_exhaustive()
    }
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            drain: Arc::new(NoopDrain),
            runner: Arc::new(NoopRunner),
            review: Arc::new(NoopReview),
            cleanup_holds: Arc::new(NoopCleanupHolds),
            list_filter: Arc::new(NoopListFilter),
            grants: Arc::new(NoopGrant),
            run_end: Arc::new(NoopRunEnd),
            messages: Arc::new(NoopMessageTurns),
        }
    }
}

impl Hooks {
    /// The core loop calls this when a run ends: the workflow hook first,
    /// then the messaging hook.
    pub async fn notify_run_ended(&self, end: &RunEnd) {
        self.run_end.on_run_ended(end).await;
        self.messages.on_run_ended(end).await;
    }
}

#[cfg(test)]
mod tests;
