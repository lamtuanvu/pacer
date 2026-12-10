//! The `assistant` loop on the `pacer-runtime` contract (S6.A1): retention of old conversations, settling of
//! turns whose process is gone, and pruning of the directories of conversations that no longer exist. It runs
//! once a minute, never on an ask or a read of the history.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::time::Duration;

pub(super) struct AssistantLoop {
    pub ctx: Ctx,
    every: Duration,
    first: Duration,
}

impl AssistantLoop {
    pub(super) fn new(ctx: Ctx) -> Self {
        let (every, first) = (Duration::from_secs(60), Duration::from_secs(10));
        // The acceptance harness cannot wait a minute: `PACER_TEST_ASSISTANT_LOOP_MS` sets both.
        #[cfg(feature = "test-seams")]
        let (every, first) = ctx
            .env
            .get("PACER_TEST_ASSISTANT_LOOP_MS")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map_or((every, first), |ms| {
                (Duration::from_millis(ms), Duration::from_millis(ms))
            });
        Self { ctx, every, first }
    }
}

impl Loop for AssistantLoop {
    fn name(&self) -> LoopName {
        LoopName::new("assistant")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(self.every)
            .first_delay(self.first)
            .deadline(Duration::from_secs(30))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        pacer_assistant_ops::assistant_ops::housekeeping::run(&self.ctx.at_now())
            .map(|_| TickReport::done())
            .map_err(|error| LoopError::msg(error.message))
    }
}
