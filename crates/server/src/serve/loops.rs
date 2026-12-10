//! The service's background loops: one `pacer-runtime` scheduler per `pacer serve`.
//!
//! S1 sub-slices register their loops in [`register`] as they land (drain, supervise, pump,
//! usage, observations, status, sweep, retention, certification). Until then the scheduler
//! runs with none, and still holds `run/runtime.lock`, writes health and stops on shutdown.
use super::update_loop::UpdateCheckLoop;
use pacer_foundation::Ctx;
use pacer_runtime::{Runtime, RuntimeOpts, health_path};

/// Builds the scheduler, registers the loops and starts them (or waits in standby when another
/// `serve` holds the lease). Never fails the service: a start error is logged.
pub(super) fn start(ctx: &Ctx, core_off: bool) -> Runtime {
    let opts = RuntimeOpts::service(
        ctx.pacer_home.clone(),
        Some(health_path(&ctx.pacer_home, core_off)),
    );
    let runtime = Runtime::new(opts);
    register(&runtime, ctx);
    if let Err(error) = runtime.start() {
        eprintln!("pacer: background loops did not start: {error}");
    }
    runtime
}

fn register(runtime: &Runtime, ctx: &Ctx) {
    if let Err(error) = runtime.register(std::sync::Arc::new(UpdateCheckLoop::new(ctx))) {
        eprintln!("pacer: update-check loop: {error}");
    }
    #[cfg(feature = "test-seams")]
    if let Some(probe) = pacer_runtime::seams::probe_from_env()
        && let Err(error) = runtime.register(probe)
    {
        eprintln!("pacer: seam probe: {error}");
    }
}
