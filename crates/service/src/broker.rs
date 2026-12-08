//! Messaging broker loop.
//!
//! Scheduling belongs to the Rust service: one tick per home, first after 1 s
//! and then every 15 s, single-flight. The broker body still runs in Core
//! (`brokerTick`) through the private loop-effects bridge until B2 ports it to
//! a native function. Keeping the scheduling here removes the second Bun
//! Worker and its SQLite connection without changing what a tick does.

use crate::{CoreEffects, Ctx, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

/// The 15-second messaging liveness broker.
pub struct Broker {
    pub effects: Arc<dyn CoreEffects>,
}

impl ServiceLoop for Broker {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Broker,
            first_delay: Duration::from_secs(1),
            every: Duration::from_secs(15),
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
            let report = self.effects.call(json!({ "kind": "broker.tick" })).await?;
            if report.get("skipped").is_some() {
                return Ok(());
            }
            Ok(())
        })
    }
}
