//! The service's background loops: one `pacer-runtime` scheduler per `pacer serve`.
//!
//! S1 sub-slices register their loops in [`register`] as they land (drain, supervise, pump,
//! usage, observations, status, sweep, retention, certification) and S5 its terminal liveness. Until then the scheduler
//! runs with none, and still holds `run/runtime.lock`, writes health and stops on shutdown.
use super::pump_loop::PumpLoop;
use super::status_loops::{ActivityLoop, ObservationsLoop, StatusLoop, StatusParts, UsageLoop};
use super::terminal_loop::TerminalLivenessLoop;
use super::undo_prune::UndoPruneLoop;
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, Runtime, RuntimeOpts, health_path};
use std::sync::Arc;

/// Builds the scheduler, registers the loops and starts them (or waits in standby when another
/// `serve` holds the lease). Never fails the service: a start error is logged.
pub(super) fn start(
    ctx: &Ctx,
    core_off: bool,
    loops: Vec<Arc<dyn Loop>>,
    status: Option<StatusParts>,
) -> Runtime {
    let opts = RuntimeOpts::service(
        ctx.pacer_home.clone(),
        Some(health_path(&ctx.pacer_home, core_off)),
    );
    let runtime = Runtime::new(opts);
    let mut loops = loops;
    if core_off {
        loops.push(Arc::new(pacer_canvas::watch::CanvasLoop::new(ctx.clone())));
        match pacer_canvas::delivery_host::DeliveryLoop::new(ctx.clone()) {
            Ok(delivery) => loops.push(Arc::new(delivery)),
            Err(e) => eprintln!("pacer: canvas delivery loop: {e}"),
        }
        loops.push(Arc::new(pacer_canvas::check::CheckLoop::new(ctx.clone())));
    }
    register(&runtime, ctx, loops, status, core_off, Some(ctx.clone()));
    pacer_jobs::engine(ctx).set_daemon(true);
    if core_off {
        // Core-on, the TypeScript service owns the job files (and `update.apply`'s restart handover).
        let engine = pacer_jobs::engine(ctx);
        engine.set_daemon(true);
        crate::native::enforcement_jobs::register(ctx);
        let looop = super::jobs_loop::JobsLoop {
            ctx: ctx.clone(),
            engine,
        };
        if let Err(error) = runtime.register(std::sync::Arc::new(looop)) {
            eprintln!("pacer: jobs loop: {error}");
        }
        if let Err(error) = runtime.register(Arc::new(TerminalLivenessLoop(ctx.clone()))) {
            eprintln!("pacer: terminal liveness loop: {error}");
        }
    }
    if let Err(error) = runtime.start() {
        eprintln!("pacer: background loops did not start: {error}");
    }
    runtime
}

fn register(
    runtime: &Runtime,
    ctx: &Ctx,
    loops: Vec<Arc<dyn Loop>>,
    status: Option<StatusParts>,
    core_off: bool,
    prune_ctx: Option<Ctx>,
) {
    let mut loops = loops;
    loops.push(Arc::new(super::assistant_loop::AssistantLoop::new(
        ctx.clone(),
    )));
    if let Some(parts) = status {
        // The status cache is refreshed in both modes. Usage, observations and the activity
        // rebuild belong to the TypeScript worker while the core runs.
        loops.push(Arc::new(StatusLoop(parts.clone())));
        if core_off {
            loops.push(Arc::new(super::broker_loop::BrokerLoop(parts.clone())));
            // The pump publishes the link outbox; while the core runs, its own pump does.
            loops.push(Arc::new(PumpLoop::new(
                parts.cache.clone(),
                parts.handle.clone(),
                parts.ctx.clone(),
            )));
            loops.push(Arc::new(UsageLoop(parts.clone())));
            loops.push(Arc::new(ObservationsLoop(parts.clone())));
            loops.push(Arc::new(ActivityLoop(parts)));
        }
    }
    // Credential-bearing undo snapshots expire after seven days even when the service stays up
    // with no connect or restart. Only where Rust owns the agent ops.
    if let Some(ctx) = prune_ctx {
        loops.push(Arc::new(UndoPruneLoop(ctx)));
    }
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
