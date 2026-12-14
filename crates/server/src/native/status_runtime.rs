//! Native `statusBrokerPartsFor` for both doors. One `StatusRuntime` is built
//! per door process with that door's plugin link, so every status op reads usage
//! and the plugin registry through the door rather than the TS core's sealed
//! `/_internal/status-broker-parts` route (deleted in B12-6).

use super::extension_calls::DoorPlugins;
use crate::{serve::core_child::CoreChild, stdio_plugins::PluginLink};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_status::{
    activity::ActivityRebuilds, cache::StatusCache, compute::StatusRuntime, login_path::LoginPaths,
};
use serde_json::{Value, json};
use std::{future::Future, io, pin::pin, sync::Arc};

/// The stdio door's plugin requests travel as lines on a channel the input loop
/// normally drains. A native status op awaits plugin entries *inside* the loop,
/// so keep draining those lines while it runs, or the door deadlocks waiting for
/// a reply the loop would only write after the op finished.
pub(crate) async fn pump_frames<T, F>(
    future: F,
    frames: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    core: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> io::Result<T>
where
    F: Future<Output = T>,
{
    use tokio::io::AsyncWriteExt;
    let mut future = pin!(future);
    loop {
        tokio::select! {
            result = &mut future => return Ok(result),
            Some(frame) = frames.recv() => {
                core.write_all(&frame).await?;
                core.flush().await?;
            }
        }
    }
}

/// The reply `statusBrokerPartsFor` gives, computed natively for one request.
pub(crate) fn broker_parts(rt: &Arc<StatusRuntime>, ctx: Ctx, params: Value) -> OpFuture<'static> {
    let rt = Arc::clone(rt);
    Box::pin(async move { pacer_status::parts::broker_parts(&ctx, params, &rt).await })
}

/// The per-account reads `account.list` composes its rows over, computed natively for one
/// request (no Core round-trip).
pub(crate) fn account_list_parts(rt: &Arc<StatusRuntime>, ctx: Ctx) -> OpFuture<'static> {
    let rt = Arc::clone(rt);
    Box::pin(async move { pacer_status::parts::account_list_parts(&ctx, &rt).await })
}

/// Adds `status` (or `statusError`, or `statusCached: true`) to the snapshot
/// probe's parts. The front door asks TypeScript only for the non-status parts;
/// status is computed read-only here, and only when the read model's 60 s
/// status cache is stale. This restores `liveSnapshot`'s status reuse
/// (`src/api/events.ts:49-55`) without a status computation on the warm path.
pub(crate) fn with_native_status<'a>(
    rt: &Arc<StatusRuntime>,
    ctx: Ctx,
    parts: OpFuture<'a>,
) -> OpFuture<'a> {
    let rt = Arc::clone(rt);
    Box::pin(async move {
        let mut parts = parts.await?;
        let fresh = pacer_task_ops::snapshot_get_ops::model()
            .lock()
            .map_err(|_| CoreError::new(Code::Internal, "read model lock poisoned"))?
            .status_cache_fresh(&ctx, pacer_read_model::STATUS_CACHE_MAX_AGE_S);
        if fresh {
            parts["statusCached"] = json!(true);
            return Ok(parts);
        }
        let strategy = pacer_read_model::fallback_strategy(&ctx.pacer_home);
        let opts = pacer_status::compute::StatusOptions {
            read_only: true,
            ..Default::default()
        };
        match pacer_status::compute::compute_status(&ctx, &strategy, &opts, &rt).await {
            Ok(status) => parts["status"] = status,
            Err(error) => parts["statusError"] = json!(error.message),
        }
        Ok(parts)
    })
}

/// Reads the login PATH in the background, once, as `void terminalEnv(ctx.env,
/// {cwd: ctx.home})` at serve start-up does. Status requests never wait on it:
/// until it finishes, and whenever it fails or is disabled, they use the
/// service PATH.
pub(crate) fn warm_login(rt: &Arc<StatusRuntime>, ctx: &Ctx) {
    let login = Arc::clone(&rt.login);
    let (env, home) = (ctx.env.clone(), ctx.home.clone());
    tokio::spawn(async move { login.warm(&env, &home).await });
}

/// The build's runner exclusions (R11, R23, R38) for the status the cache and `snapshot.get`
/// serve, as `routing.route` applies them.
fn mark_unsupported_providers(strategy: &serde_json::Value, providers: &mut [serde_json::Value]) {
    pacer_routing::support::mark_unsupported(
        strategy,
        providers,
        &pacer_routing::support::LocalHost,
    );
}

/// Installs the exclusions every serving status runtime needs.
pub(crate) fn install_exclusions() {
    pacer_status::compute::set_provider_exclusions(mark_unsupported_providers);
    debug_assert!(pacer_status::compute::exclusions_installed());
}

pub(crate) fn build(door: Arc<dyn pacer_status::usage::PluginDoor>) -> Arc<StatusRuntime> {
    install_exclusions();
    let runtime = Arc::new(StatusRuntime {
        usage: pacer_status::usage::NativeUsage::new(door.clone()),
        door,
        login: LoginPaths::new(),
        activity: ActivityRebuilds::new(),
    });
    super::usage_jobs::set_status(&runtime);
    let mode_rt = Arc::clone(&runtime);
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        pacer_workflow_run::pacing::install_mode_reader(Arc::new(move |ctx| {
            let Ok(strategy) = pacer_config::strategy::load_strategy(&ctx.pacer_home) else {
                return "normal".into();
            };
            let options = pacer_status::compute::StatusOptions {
                cache_only: true,
                ..Default::default()
            };
            handle
                .block_on(pacer_status::compute::compute_status(
                    ctx, &strategy, &options, &mode_rt,
                ))
                .ok()
                .and_then(|s| s["mode"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "normal".into())
        }));
    }
    runtime
}

/// The service-owned status cache fed by this door's runtime. `run_serve`
/// owns the single instance; the snapshot read cache reads status from it
/// instead of asking Core (`B12-8`).
pub(crate) fn status_cache(rt: &Arc<StatusRuntime>, ctx: &Ctx) -> Arc<StatusCache> {
    let cache = StatusCache::new(rt.clone());
    // A standby serve runs no status loop; a cold read refreshes lazily instead.
    let lazy_ctx = ctx.clone();
    cache.lazy_refresh_with(move || lazy_ctx.at_now());
    cache
}

/// The HTTP serve door's runtime, shared by every request of one serve.
pub(crate) fn serve_runtime(core: Arc<CoreChild>) -> Arc<StatusRuntime> {
    // Core-off there is no plugin path: the built-in readers answer (design §3.4).
    if pacer_foundation::core_off::is_off() {
        return build(pacer_status::readers::BuiltinDoor::new());
    }
    build(Arc::new(DoorPlugins::http(core)))
}

/// The stdio door's runtime, shared by one connection's requests.
pub(crate) fn stdio_runtime(link: Arc<PluginLink>) -> Arc<StatusRuntime> {
    if pacer_foundation::core_off::is_off() {
        return build(pacer_status::readers::BuiltinDoor::new());
    }
    build(Arc::new(DoorPlugins::stdio(link)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    /// B4: once the runtime is built, the status providers carry the build's exclusions, so the
    /// status cache behind `snapshot.get` never offers a runner `routing.route` refuses.
    #[test]
    fn building_the_runtime_installs_the_build_exclusions() {
        let _rt = build(pacer_status::readers::BuiltinDoor::new());
        assert!(pacer_status::compute::exclusions_installed());
        let strategy = json!({
            "accounts": {"c": {"name": "c", "kind": "cursor"}, "x": {"name": "x", "kind": "codex"}},
            "runners": {
                "cursor": {"id": "cursor", "agent": "cursor", "account": "c"},
                "codex": {"id": "codex", "agent": "codex", "account": "x"}
            }
        });
        let mut providers = vec![
            json!({"id": "cursor", "unavailableReason": "Host offline"}),
            json!({"id": "codex"}),
        ];
        pacer_status::compute::exclude_unsupported(&strategy, &mut providers);
        assert_eq!(
            providers[0]["unavailableReason"],
            "cursor ACP not verified in this build"
        );
        assert!(providers[1].get("unavailableReason").is_none());
    }
}
