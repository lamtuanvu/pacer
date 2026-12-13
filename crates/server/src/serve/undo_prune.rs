//! The undo-snapshot retention loop (S4.3 prune, run daily): snapshots can hold credentials
//! and expire after seven days, so a service that never restarts must still drop them.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::time::Duration;

pub(super) struct UndoPruneLoop(pub Ctx);

impl Loop for UndoPruneLoop {
    fn name(&self) -> LoopName {
        LoopName::new("undo-prune")
    }

    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(24 * 3600))
            .first_delay(Duration::from_secs(300))
            .deadline(Duration::from_secs(60))
    }

    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let ctx = self.0.at_now();
        let engine = pacer_agent_connect::ops::engine(&ctx, &pacer_planners::registry())
            .map_err(|e| LoopError::msg(e.message))?;
        // A busy lock is a connect in flight, which prunes by itself.
        if let Err(e) = engine.prune_expired(ctx.now.floor() as i64)
            && !e.message.contains("lock is busy")
        {
            return Err(LoopError::msg(e.message));
        }
        Ok(TickReport::done())
    }
}
