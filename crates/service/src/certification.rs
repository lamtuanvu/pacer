//! Certification schedule loop.
//!
//! First tick after 2 s, then every 10 minutes. The tick body stays in Core
//! (`tick` from `src/dispatch/certification-schedule.ts`) via the private
//! loop-effects bridge until B2 ports it natively; only the cadence and the
//! single-flight scheduler move to Rust.

use crate::{CoreEffects, Ctx, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use serde_json::json;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

/// The ten-minute certification probe ticker.
pub struct Certification {
    pub effects: Arc<dyn CoreEffects>,
}

impl ServiceLoop for Certification {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Certification,
            first_delay: Duration::from_secs(2),
            every: Duration::from_secs(600),
            jitter: Duration::ZERO,
        }
    }

    fn tick<'a>(
        &'a self,
        _ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        Box::pin(async move {
            if stop.stopped() {
                return Ok(());
            }
            self.effects
                .call(json!({ "kind": "certification.tick" }))
                .await?;
            Ok(())
        })
    }
}
