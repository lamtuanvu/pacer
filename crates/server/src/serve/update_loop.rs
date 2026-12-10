//! The daily release check as a scheduler loop. The 24 h cache in `update-check.json` decides
//! whether a tick fetches, so ticking hourly keeps the file fresh without extra requests, and
//! an opt-out (`PACER_NO_UPDATE_CHECK=1` or strategy `update_check: false`) makes it a no-op.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, StopPhase, TickCx, TickReport};
use std::time::Duration;

pub(super) struct UpdateCheckLoop {
    ctx: Ctx,
}

impl UpdateCheckLoop {
    pub(super) fn new(ctx: &Ctx) -> Self {
        Self { ctx: ctx.clone() }
    }
}

impl Loop for UpdateCheckLoop {
    fn name(&self) -> LoopName {
        LoopName::new("update-check")
    }

    fn schedule(&self) -> Schedule {
        let seconds = |name: &str, default: u64| {
            self.ctx
                .env
                .get(name)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(default)
        };
        // A short first delay keeps start-up quiet; the feed has its own 3 s deadline.
        Schedule::every(Duration::from_secs(seconds(
            "PACER_UPDATE_CHECK_EVERY_S",
            3600,
        )))
        .first_delay(Duration::from_secs(seconds(
            "PACER_UPDATE_CHECK_FIRST_S",
            30,
        )))
        .jitter(Duration::from_secs(60))
        .deadline(Duration::from_secs(10))
        .phase(StopPhase::Housekeeping)
    }

    fn tick(&self, cx: &TickCx) -> Result<TickReport, LoopError> {
        if cx.is_cancelled() {
            return Ok(TickReport::done());
        }
        pacer_update::daily_check(&self.ctx.at_now());
        Ok(TickReport::done())
    }
}
