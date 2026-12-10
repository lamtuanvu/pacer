//! The cleanup loops on the one scheduler: the hourly worktree sweep (R55) and the daily
//! retention and history maintenance (R56). Both are housekeeping, so they stop last.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::{sync::Arc, time::Duration};

/// Hourly, and once at start-up (`autoCleanSweep`). A tick may run git for every settled task.
struct Sweep {
    ctx: Ctx,
}

impl Loop for Sweep {
    fn name(&self) -> LoopName {
        LoopName::new("sweep")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(3_600)).deadline(Duration::from_secs(600))
    }
    fn tick(&self, cx: &TickCx) -> Result<TickReport, LoopError> {
        pacer_cleanup::auto_clean_sweep(&self.ctx.at_now(), &|| cx.is_cancelled())
            .map(|_| TickReport::done())
            .map_err(LoopError::msg)
    }
}

/// Daily, first run 250 ms after start: archive settled tasks, expire drafts, trim the change
/// log. A run that finds another archive or restore running fails and retries with backoff.
struct Retention {
    ctx: Ctx,
}

impl Loop for Retention {
    fn name(&self) -> LoopName {
        LoopName::new("retention")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(86_400))
            .first_delay(Duration::from_millis(250))
            .deadline(Duration::from_secs(3_600))
    }
    fn tick(&self, _cx: &TickCx) -> Result<TickReport, LoopError> {
        pacer_cleanup::maintain(&self.ctx.at_now())
            .map(|_| TickReport::done())
            .map_err(LoopError::msg)
    }
}

pub(super) fn loops(ctx: &Ctx) -> Vec<Arc<dyn Loop>> {
    vec![
        Arc::new(Sweep { ctx: ctx.clone() }),
        Arc::new(Retention { ctx: ctx.clone() }),
    ]
}
