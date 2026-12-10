//! The `jobs` loop on the `pacer-runtime` contract.
use crate::{JobEngine, store};
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::{sync::Arc, time::Duration};

/// Every 2 s: fail jobs whose owner died, and remove finished jobs older than a day.
pub struct JobsLoop {
    pub ctx: Ctx,
    pub engine: Arc<JobEngine>,
}

impl Loop for JobsLoop {
    fn name(&self) -> LoopName {
        LoopName::new("jobs")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(2)).deadline(Duration::from_secs(30))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let ctx = self.ctx.at_now();
        self.engine.recover(&ctx);
        store::reap(&ctx);
        Ok(TickReport::done())
    }
}
