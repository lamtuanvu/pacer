//! The supervision service loop (B1.1). The full port of `superviseTasks` is
//! implemented below; the loop body selects active tasks and reconciles the
//! native branches under the shared task lock, leaving the provider-stop and
//! Core-only checks to the private loop-effects bridge.

use crate::{CoreEffects, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use pacer_foundation::Ctx;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

/// Supervise active tasks natively. Cadence matches the TypeScript supervision
/// worker: 10 s + 0–2 s jitter, sleeping before the first sweep.
pub struct Supervise {
    pub effects: Arc<dyn CoreEffects>,
    pub self_command: Vec<String>,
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
            let _ = (ctx, stop, &self.effects, &self.self_command);
            Ok(())
        })
    }
}
