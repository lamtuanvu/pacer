//! Extension points of the core loop.
//!
//! Later steps (workflow, messaging, assistant) plug into the core loop
//! through the traits here, so they never edit the core-loop crates. Every
//! trait has a no-op default (`Noop*`), and [`Hooks`] bundles one
//! `Arc<dyn ...>` per point. The core loop holds a [`Hooks`] and calls it at
//! the named point; a later step builds a [`Hooks`] with its own
//! implementations.
//!
//! Hook methods are synchronous and must be quick: they decide, they do not
//! wait on the process layer. This crate has no dependencies, in particular
//! none on the process layer or the driver crate. The permission profile and
//! MCP injection types in [`profile`] are defined here so the driver trait
//! (`pacer-exec`) and the Claude driver can consume them.

pub mod profile;
pub mod workflow;

use std::sync::Arc;

pub use profile::{
    AskProfile, DriverLaunch, LaunchMode, McpServerSpec, PermissionProfile, SecretEnv,
};
pub use workflow::{
    CleanupHoldsHook, DrainHook, GrantDecision, GrantHook, HoldAction, IssuedGrant, ListFilterHook,
    MergeOutcome, NoopCleanupHolds, NoopDrain, NoopGrant, NoopListFilter, NoopReview, NoopRunEnd,
    NoopRunner, PlannerPin, ReviewHook, RunEnd, RunEndHook, RunnerHook, TaskRef,
};

/// Message-turn hooks for the messaging area (S5.6).
pub trait MessageTurnHooks: Send + Sync {
    /// A run (task attempt) ended; messaging reports it to its thread.
    fn on_run_ended(&self, _end: &RunEnd) {}
    /// The task layer wants a message turn started for this task if its
    /// thread is idle (restart work for a turn). Returns whether one started.
    fn start_turn_if_idle(&self, _task: &TaskRef) -> bool {
        false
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
    pub fn notify_run_ended(&self, end: &RunEnd) {
        self.run_end.on_run_ended(end);
        self.messages.on_run_ended(end);
    }
}

#[cfg(test)]
mod tests;
