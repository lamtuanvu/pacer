pub mod health;
pub mod runner_spawn;
pub mod scheduler;
pub mod supervise;

pub use health::Health;
pub use runner_spawn::launch;
pub use scheduler::{ServiceLoops, tick_once};
pub use supervise::Supervise;

use pacer_foundation::{Ctx, api::CoreError};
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

pub struct LoopSpec {
    pub name: LoopName,
    pub first_delay: Duration,
    pub every: Duration,
    pub jitter: Duration,
}

pub trait ServiceLoop: Send + Sync + 'static {
    fn spec(&self) -> LoopSpec;
    /// One pass. `stop` flips when the service is stopping; long passes check it between records.
    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>>;
}

#[derive(Clone, Debug)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl Default for StopFlag {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    #[error("{0}")]
    Core(#[from] CoreError),
    #[error(transparent)]
    Lock(#[from] pacer_foundation::lock::LockError),
    #[error("{0}")]
    Other(String),
}

/// Effects that still run in Core (`/_internal/loop-effects`).
pub trait CoreEffects: Send + Sync + 'static {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>>;
}

pub struct NoCoreEffects;
impl CoreEffects for NoCoreEffects {
    fn call<'a>(
        &'a self,
        _request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        Box::pin(async {
            Err(CoreError::new(
                pacer_foundation::api::Code::PluginUnavailable,
                "no Core for loop effects",
            ))
        })
    }
}
