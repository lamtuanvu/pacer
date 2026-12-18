//! The CLI's own plugin host. TypeScript's CLI runs an enabled planner provider in its own
//! process (`pluginRegistry(ctx)`, started on first call); so does this one. The host starts
//! lazily, serves the verb, and [`shutdown`] stops every child it started (`$/shutdown`, then
//! kill) when the verb ends, so nothing outlives the CLI. It leaves `run/plugins` to the
//! service: it never records, sweeps or forgets the service's children.
use crate::{HostLane, planner_check};
use pacer_agent_connect::{ops::Registry, record::PlannerRecord};
use pacer_doctor::PlannerChecker;
use pacer_foundation::{Ctx, api::CoreError};
use pacer_plugin_registry::{Host, HostConfig};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

struct Cli {
    runtime: tokio::runtime::Runtime,
    host: Arc<Host>,
}

static CLI: Mutex<Option<Arc<Cli>>> = Mutex::new(None);

/// The `pacer` executable that runs `_attempt-exec`, the start gate; none for another binary.
fn gate_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_str()?.to_owned();
    let named = stem == "pacer" || (cfg!(feature = "test-seams") && stem == "pacer-test-seams");
    named.then_some(exe)
}

fn started(ctx: &Ctx) -> Option<Arc<Cli>> {
    let mut slot = CLI
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cli) = slot.as_ref() {
        return Some(Arc::clone(cli));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .ok()?;
    let mut cfg = HostConfig::from_ctx(ctx, gate_exe(), true);
    cfg.require_gate = true;
    cfg.sweep = false;
    let host = {
        let _inside = runtime.enter();
        Host::serving(cfg)
    };
    let cli = Arc::new(Cli { runtime, host });
    *slot = Some(Arc::clone(&cli));
    Some(cli)
}

/// The way to the planner plugins this process runs, started on first use.
pub fn lane(ctx: &Ctx) -> Option<Arc<dyn pacer_planners::lease::ProviderLane>> {
    let cli = started(ctx)?;
    Some(Arc::new(HostLane {
        host: Arc::clone(&cli.host),
        ctx: ctx.clone(),
        handle: Some(cli.runtime.handle().clone()),
    }))
}

/// The planners of a CLI verb: the canonical bundle while `plugins.disabled` allows it (an
/// unreadable config leaves it on, as the verbs always had it), then the enabled providers this
/// process runs.
pub fn registry(ctx: &Ctx) -> Registry {
    let bundle = pacer_planners::bundle_enabled(ctx).unwrap_or(true);
    pacer_planners::registry_for(ctx, None, bundle, lane(ctx))
}

/// Stops every plugin child this process started. Call it once, when the verb has ended and
/// before the process exits.
pub fn shutdown() {
    let cli = CLI
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(cli) = cli {
        cli.runtime.block_on(cli.host.shutdown());
        if let Some(cli) = Arc::into_inner(cli) {
            cli.runtime.shutdown_timeout(Duration::from_secs(3));
        }
    }
}

struct CliPlannerCheck;

impl PlannerChecker for CliPlannerCheck {
    fn intact(&self, ctx: &Ctx, target: &str, record: &PlannerRecord) -> Result<bool, CoreError> {
        let bundle = pacer_planners::bundle_enabled(ctx)?;
        let lane = lane(ctx);
        let registry = pacer_planners::registry_for(ctx, None, bundle, lane.clone());
        planner_check(ctx, &registry, bundle, lane.as_deref(), target, record)
    }
}

/// Registers the doctor's `Planner check` for `pacer doctor` in this process.
pub fn register_doctor() {
    pacer_doctor::set_planner_checker(Some(Arc::new(CliPlannerCheck)));
}
