//! The service's background loops: one `pacer-runtime` scheduler per `pacer serve`.
//!
//! S1 sub-slices register their loops in [`register`] as they land (drain, supervise, pump,
//! usage, observations, status, sweep, retention, certification). Until then the scheduler
//! runs with none, and still holds `run/runtime.lock`, writes health and stops on shutdown.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, Runtime, RuntimeOpts, health_path};
use std::sync::Arc;

/// Builds the scheduler, registers the loops and starts them (or waits in standby when another
/// `serve` holds the lease). Never fails the service: a start error is logged.
pub(super) fn start(ctx: &Ctx, core_off: bool, loops: Vec<Arc<dyn Loop>>) -> Runtime {
    let opts = RuntimeOpts::service(
        ctx.pacer_home.clone(),
        Some(health_path(&ctx.pacer_home, core_off)),
    );
    let runtime = Runtime::new(opts);
    register(&runtime, loops);
    if let Err(error) = runtime.start() {
        eprintln!("pacer: background loops did not start: {error}");
    }
    runtime
}

fn register(runtime: &Runtime, loops: Vec<Arc<dyn Loop>>) {
    for looop in loops {
        let name = looop.name();
        if let Err(error) = runtime.register(looop) {
            eprintln!("pacer: loop {name}: {error}");
        }
    }
    #[cfg(feature = "test-seams")]
    if let Some(probe) = pacer_runtime::seams::probe_from_env()
        && let Err(error) = runtime.register(probe)
    {
        eprintln!("pacer: seam probe: {error}");
    }
    #[cfg(not(feature = "test-seams"))]
    let _ = runtime;
}
