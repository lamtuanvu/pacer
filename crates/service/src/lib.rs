//! Service loops: the scheduler and the supervision loop that run in the Rust
//! `pacer serve` process. TypeScript core still answers the private effects the
//! loops cannot perform themselves (`/_internal/loop-effects`); that boundary is
//! removed one loop body at a time during M3 B1.
//!
//! One process runs a given loop for a home: `pacer_server::serve::run_serve`
//! starts the loops after the core child is spawned and stops them before the
//! core child shuts down. Each loop is single-flight: a tick never overlaps
//! itself, and a stop flag is checked between records of a long tick.

#![allow(clippy::result_large_err)] // LoopError carries CoreError, the shared operation ABI.

pub mod broker;
pub mod certification;
pub mod clean;
pub mod drain;
pub mod health;
pub mod history;
pub mod jobs_recovery;
pub mod observations;
pub mod pump;
pub mod runner_spawn;
pub mod scheduler;
pub mod supervise;
pub mod usage;

pub use broker::Broker;
pub use certification::Certification;
pub use clean::{CleanOptions, CleanResult, Kept, Sweep, auto_clean_task, clean, sweep_once};
pub use drain::{DrainOutcome, RunnerSpawn, drain_queue};
pub use health::{Health, LoopHealth};
pub use history::{History, maintain_history};
pub use jobs_recovery::recover_jobs;
pub use observations::Observations;
pub use pump::Pump;
pub use scheduler::{ServiceLoops, tick_once};
pub use supervise::Supervise;
pub use usage::{CoreUsageRefresher, RefreshOutcome, RefreshResult, Usage, UsageRefresher};

use pacer_foundation::{Ctx, api::CoreError, lock::LockError};
use serde_json::Value;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The loops the Rust service knows how to schedule. `as_str` is the name used
/// in `state/service-loops.json`, in `_service-tick <loop>` and in the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoopName {
    Supervise,
    Pump,
    Sweep,
    History,
    Broker,
    Certification,
    Usage,
    Observations,
}

impl LoopName {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supervise => "supervise",
            Self::Pump => "pump",
            Self::Sweep => "sweep",
            Self::History => "history",
            Self::Broker => "broker",
            Self::Certification => "certification",
            Self::Usage => "usage",
            Self::Observations => "observations",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "supervise" => Some(Self::Supervise),
            "pump" => Some(Self::Pump),
            "sweep" => Some(Self::Sweep),
            "history" => Some(Self::History),
            "broker" => Some(Self::Broker),
            "certification" => Some(Self::Certification),
            "usage" => Some(Self::Usage),
            "observations" => Some(Self::Observations),
            _ => None,
        }
    }
}

impl std::fmt::Display for LoopName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cadence of one loop. The first tick comes after `first_delay`; later ticks
/// are `every` plus up to `jitter` of deterministic-enough spread so restarts
/// do not synchronise loops across machines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopSpec {
    pub name: LoopName,
    pub first_delay: Duration,
    pub every: Duration,
    pub jitter: Duration,
}

/// One pass of a service loop. Long passes check `stop` between records and
/// return early when it flips, so service shutdown does not wait for a full pass.
pub trait ServiceLoop: Send + Sync + 'static {
    fn spec(&self) -> LoopSpec;

    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>>;
}

/// Set by `ServiceLoops::stop` and handed to every in-flight tick.
#[derive(Clone, Debug, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub(crate) fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    #[error("{0}")]
    Core(#[from] CoreError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error("{0}")]
    Other(String),
}

impl LoopError {
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }

    /// Store errors cross this boundary as text: the loop error surface is the
    /// health file and the console error line, not a typed store API.
    pub fn store(error: pacer_store::StoreError) -> Self {
        Self::Other(error.to_string())
    }
}

/// Steps that still run in Core (`/_internal/loop-effects`). Implemented by the
/// composition crates over `pacer_core_bridge::loop_effects_sync`; the loop
/// bodies only see this trait so a test can supply a recorder.
pub trait CoreEffects: Send + Sync + 'static {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>>;
}
