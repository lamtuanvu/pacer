//! The service's background loops: one `pacer-runtime` scheduler per `pacer serve`.
//!
//! S1 sub-slices register their loops in [`register`] as they land (drain, supervise, pump,
//! usage, observations, status, sweep, retention, certification) and S5 its terminal liveness. Until then the scheduler
//! runs with none, and still holds `run/runtime.lock`, writes health and stops on shutdown.
use super::pump_loop::PumpLoop;
use super::status_loops::{ActivityLoop, ObservationsLoop, StatusLoop, StatusParts, UsageLoop};
use super::terminal_loop::TerminalLivenessLoop;
use pacer_foundation::Ctx;
use pacer_runtime::{Runtime, RuntimeOpts, health_path};

/// Builds the scheduler, registers the loops and starts them (or waits in standby when another
/// `serve` holds the lease). Never fails the service: a start error is logged.
pub(super) fn start(ctx: &Ctx, core_off: bool, status: Option<StatusParts>) -> Runtime {
    let opts = RuntimeOpts::service(
        ctx.pacer_home.clone(),
        Some(health_path(&ctx.pacer_home, core_off)),
    );
    let runtime = Runtime::new(opts);
    register(&runtime, status, core_off);
    if core_off
        && let Err(error) = runtime.register(std::sync::Arc::new(TerminalLivenessLoop(ctx.clone())))
    {
        eprintln!("pacer: terminal liveness loop: {error}");
    }
    if let Err(error) = runtime.start() {
        eprintln!("pacer: background loops did not start: {error}");
    }
    runtime
}

fn register(runtime: &Runtime, status: Option<StatusParts>, core_off: bool) {
    if let Some(parts) = status {
        // The status cache is refreshed in both modes. Usage, observations and the activity
        // rebuild belong to the TypeScript worker while the core runs.
        let mut loops: Vec<std::sync::Arc<dyn pacer_runtime::Loop>> =
            vec![std::sync::Arc::new(StatusLoop(parts.clone()))];
        if core_off {
            // The pump publishes the link outbox; while the core runs, its own pump does.
            loops.push(std::sync::Arc::new(PumpLoop::new(
                parts.cache.clone(),
                parts.handle.clone(),
                parts.ctx.clone(),
            )));
            loops.push(std::sync::Arc::new(UsageLoop(parts.clone())));
            loops.push(std::sync::Arc::new(ObservationsLoop(parts.clone())));
            loops.push(std::sync::Arc::new(ActivityLoop(parts)));
        }
        for looop in loops {
            if let Err(error) = runtime.register(looop) {
                eprintln!("pacer: status loop: {error}");
            }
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
