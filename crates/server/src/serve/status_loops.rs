//! The status-side loops on the `pacer-runtime` contract (S1.5): `status` (60 s), `usage`
//! (15 min, first run at 3 s), `observations` (60 s) and `activity` (hourly rebuild of the
//! activity profile). They replace the tokio interval `StatusCache::start` used to run.
//!
//! Each tick is blocking, as the contract requires; the async status work runs on the service's
//! Tokio runtime through a `Handle`, so a tick never needs a runtime of its own.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use pacer_status::{cache::StatusCache, compute::StatusRuntime};
use std::{sync::Arc, time::Duration};
use tokio::runtime::Handle;

/// What the loops share with the rest of the service.
#[derive(Clone)]
pub(super) struct StatusParts {
    pub runtime: Arc<StatusRuntime>,
    pub cache: Arc<StatusCache>,
    pub ctx: Ctx,
    pub handle: Handle,
}

impl StatusParts {
    fn now(&self) -> Ctx {
        self.ctx.at_now()
    }
}

/// Refreshes the service-owned status cache every 60 s (`http.ts:1044`).
pub(super) struct StatusLoop(pub StatusParts);

impl Loop for StatusLoop {
    fn name(&self) -> LoopName {
        LoopName::new("status")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(60)).deadline(Duration::from_secs(120))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let parts = &self.0;
        parts.handle.block_on(parts.cache.refresh(&parts.now()));
        Ok(TickReport::done())
    }
}

/// Reads every account's usage at most once per 15 minutes, then refreshes status so the new
/// readings show at once.
pub(super) struct UsageLoop(pub StatusParts);

impl Loop for UsageLoop {
    fn name(&self) -> LoopName {
        LoopName::new("usage")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(15 * 60))
            .first_delay(Duration::from_secs(3))
            .deadline(Duration::from_secs(60))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let parts = &self.0;
        let ctx = parts.now();
        let refreshed = parts.handle.block_on(async {
            pacer_status::refresh::refresh_all_usage(parts.runtime.usage.as_ref(), &ctx, true).await
        });
        if let Err(error) = refreshed {
            return Err(LoopError::msg(error.message));
        }
        parts
            .handle
            .block_on(parts.cache.refresh_after_pending(&parts.now()));
        Ok(TickReport::done())
    }
}

/// Stores what status says about each runner as dispatch observations, behind the
/// `work_refresh` backoff (`src/dispatch/refresh.ts`).
pub(super) struct ObservationsLoop(pub StatusParts);

impl Loop for ObservationsLoop {
    fn name(&self) -> LoopName {
        LoopName::new("observations")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(60))
            .first_delay(Duration::from_secs(5))
            .deadline(Duration::from_secs(30))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let parts = &self.0;
        // No status yet (the first refresh has not finished) is not a failure: try next time.
        let Ok(status) = parts.handle.block_on(parts.cache.get()) else {
            return Ok(TickReport::done());
        };
        // The clock at the resolution the refresh reads it, as every other refresh caller does.
        let at = pacer_dispatch_ops::planning_ops::refresh_ctx(&parts.now());
        pacer_dispatch_ops::planning_ops::refresh_observations(&at, &status, None, false)
            .map(|_| TickReport::done())
            .map_err(|error| LoopError::msg(error.message))
    }
}

/// Rebuilds `activity.json` when it is older than its 24 h life (under `activity.lock`).
pub(super) struct ActivityLoop(pub StatusParts);

impl Loop for ActivityLoop {
    fn name(&self) -> LoopName {
        LoopName::new("activity")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(3600))
            .first_delay(Duration::from_secs(30))
            .deadline(Duration::from_secs(300))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let parts = &self.0;
        let ctx = parts.now();
        // `load_activity` with writes allowed rebuilds a stale file in the background; wait for
        // that rebuild here so its health is the loop's.
        parts
            .handle
            .block_on(async {
                pacer_status::activity::load_activity(&ctx, false, &parts.runtime.activity)
                    .await
                    .map(|_| ())
            })
            .map(|()| TickReport::done())
            .map_err(|error| LoopError::msg(error.message))
    }
}
