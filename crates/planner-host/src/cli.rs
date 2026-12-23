//! The CLI's own plugin host. TypeScript's CLI runs an enabled planner provider in its own
//! process (`pluginRegistry(ctx)`, started on first call); so does this one. The host starts
//! lazily, serves the verb, and [`shutdown`] stops every child it started (`$/shutdown`, then
//! kill) when the verb ends, so nothing outlives the CLI. It leaves `run/plugins` to the
//! service: it never records, sweeps or forgets the service's children.
use crate::{HostLane, planner_check};
use pacer_agent_connect::{ops::Registry, record::PlannerRecord};
use pacer_doctor::PlannerChecker;
use pacer_endpoints::plugin::{EndpointGuard, EndpointPlugins, ModelsCall, TestCall, set_provider};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::{Host, HostConfig, endpoint};
use serde_json::Value;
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
    guard_exits(&runtime, &host);
    let cli = Arc::new(Cli { runtime, host });
    *slot = Some(Arc::clone(&cli));
    Some(cli)
}

/// Stops the children, from a thread that may block, within a bound.
fn stop(handle: &tokio::runtime::Handle, host: &Arc<Host>) {
    let (handle, host) = (handle.clone(), Arc::clone(host));
    let _ = std::thread::spawn(move || {
        handle.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(5), host.shutdown()).await;
        });
    })
    .join();
}

/// The ways out that skip [`shutdown`]: a panic that ends the main thread, and SIGTERM or SIGINT.
/// Both stop the children first (TypeScript's CLI does neither: its children end when their
/// stdin closes with the process, if they read it). A signal ends the process with 128 plus its
/// number, as a shell reports it.
fn guard_exits(runtime: &tokio::runtime::Runtime, host: &Arc<Host>) {
    let (handle, owned) = (runtime.handle().clone(), Arc::clone(host));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        // A panic of another thread is caught and handled by whoever joined it.
        if std::thread::current().name() == Some("main") {
            stop(&handle, &owned);
        }
    }));
    let owned = Arc::clone(host);
    runtime.spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            return;
        };
        let code = tokio::select! {
            _ = term.recv() => 143,
            _ = int.recv() => 130,
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), owned.shutdown()).await;
        std::process::exit(code);
    });
}

/// The way to the planner plugins this process runs, started on first use.
pub fn lane(ctx: &Ctx) -> Option<Arc<dyn crate::lease::ProviderLane>> {
    let cli = started(ctx)?;
    Some(Arc::new(HostLane {
        host: Arc::clone(&cli.host),
        ctx: ctx.clone(),
        handle: Some(cli.runtime.handle().clone()),
    }))
}

/// The planners of a CLI verb: the canonical bundle while `plugins.disabled` allows it, then the
/// enabled providers this process runs. A strategy file that cannot be read is the error, as
/// `registry.find` throws it in TypeScript: nobody can tell which planner may write.
#[allow(clippy::result_large_err)]
pub fn registry(ctx: &Ctx) -> Result<Registry, CoreError> {
    let bundle = pacer_planners::bundle_enabled(ctx)?;
    Ok(crate::registry_for(ctx, None, bundle, lane(ctx)))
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

/// The endpoint plugins of a verb this process answers itself. The host starts only when one is asked,
/// which is while `pacer-endpoints` is off.
struct CliEndpoints;

impl CliEndpoints {
    fn plugins(ctx: &Ctx) -> Option<Arc<dyn EndpointPlugins>> {
        let cli = started(ctx)?;
        Some(endpoint::plugins(&cli.host, cli.runtime.handle().clone()))
    }

    fn asked(ctx: &Ctx) -> Result<Arc<dyn EndpointPlugins>, CoreError> {
        Self::plugins(ctx)
            .ok_or_else(|| CoreError::new(Code::Internal, "the plugin host could not start"))
    }
}

impl EndpointPlugins for CliEndpoints {
    fn provider(&self, ctx: &Ctx) -> Result<Option<String>, CoreError> {
        Self::plugins(ctx).map_or(Ok(None), |plugins| plugins.provider(ctx))
    }
    fn models(&self, ctx: &Ctx, id: &str, call: ModelsCall) -> Result<Value, CoreError> {
        Self::asked(ctx)?.models(ctx, id, call)
    }
    fn launch_env(&self, ctx: &Ctx, id: &str, params: Value) -> Result<Value, CoreError> {
        Self::asked(ctx)?.launch_env(ctx, id, params)
    }
    fn test(&self, ctx: &Ctx, id: &str, call: TestCall) -> Result<Value, CoreError> {
        Self::asked(ctx)?.test(ctx, id, call)
    }
}

/// Let an installed endpoint plugin answer for an operation this process runs with no service, as
/// TypeScript's CLI does, until the guard drops. [`shutdown`] stops what it started.
pub fn register_endpoints(ctx: &Ctx) -> EndpointGuard {
    set_provider(&ctx.pacer_home, Arc::new(CliEndpoints))
}

struct CliPlannerCheck;

impl PlannerChecker for CliPlannerCheck {
    fn intact(&self, ctx: &Ctx, target: &str, record: &PlannerRecord) -> Result<bool, CoreError> {
        let bundle = pacer_planners::bundle_enabled(ctx)?;
        let lane = lane(ctx);
        let registry = crate::registry_for(ctx, None, bundle, lane.clone());
        planner_check(ctx, &registry, bundle, lane.as_deref(), target, record)
    }
}

/// Registers the doctor's `Planner check` for `pacer doctor` in this process.
pub fn register_doctor() {
    pacer_doctor::set_planner_checker(Some(Arc::new(CliPlannerCheck)));
}
