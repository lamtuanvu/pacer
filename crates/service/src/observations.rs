//! Dispatch observation refresh loop.
//!
//! First tick after 1 s, then every 60 s, and only scheduled when pump polling
//! is on (the same gate the TypeScript worker used). The body stays in Core
//! (`refreshObservations`) through the private loop-effects bridge until B2
//! ports the full `dispatch.refresh` natively.

use crate::{CoreEffects, Ctx, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use serde_json::json;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

/// The one-minute observation refresher.
pub struct Observations {
    pub effects: Arc<dyn CoreEffects>,
}

impl ServiceLoop for Observations {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Observations,
            first_delay: Duration::from_secs(1),
            every: Duration::from_secs(60),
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
                .call(json!({ "kind": "observations.refresh" }))
                .await?;
            Ok(())
        })
    }
}
