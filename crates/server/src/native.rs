pub(crate) mod agent_apply_sync;
pub(crate) mod extension_calls;
pub(crate) mod forward;
pub(crate) mod pairing;
pub(crate) mod register;
pub(crate) use account_list_ops::needs_account_list_bridge;
use pacer_account_ops::account_list_ops;
use pacer_assistant_ops::assistant_ops;
use pacer_config_ops::config_writes;
pub(crate) use pacer_core_bridge::config_sync;
pub(crate) use pacer_core_bridge::core_bridge_sync;
pub(crate) use pacer_core_bridge::dispatch_parts_sync;
use pacer_dispatch_ops::dependency_writes;
use pacer_dispatch_ops::insights_ops;
use pacer_dispatch_ops::planning_ops;
pub(crate) use pacer_dispatch_ops::preview_ops;
use pacer_setup::doctor_ops;
pub(crate) mod preview_bridge;
pub use preview_bridge::dispatch_preview_stays_forwarded;
use pacer_foundation::{
    Ctx,
    api::{CoreError, NativeOp, Registry},
};
use serde_json::Value;
pub(crate) mod dispatch_enforcement_sync;
pub use dispatch_enforcement_sync::dispatch_enforcement_stays_forwarded;
pub(crate) use pacer_dispatch_ops::enforcement_ops;
pub use pacer_task_ops::session_lifecycle_ops::session_lifecycle_stays_forwarded;
pub(crate) mod dispatch_lifecycle_sync;
use pacer_config_ops::engine_ops;
use pacer_config_ops::host_check_clean_setup_ops;
use pacer_config_ops::host_mut_ops;
use pacer_config_ops::host_read_ops;
pub(crate) use pacer_core_bridge::host_mut_sync;
pub(crate) use pacer_core_bridge::host_read_sync;
use pacer_task_ops::attention_ops;
pub(crate) mod install_apply_sync;
pub(crate) use pacer_machine_ops::client_ops;
use pacer_machine_ops::machine_identity;
pub(crate) use pacer_task_ops::session_lifecycle_ops;
mod local_lists;
mod meta_ops;
pub(crate) mod op_slice;
pub(crate) use pacer_config_ops::p8_bridge_ops;
pub(crate) use pacer_core_bridge::msg_write_sync;
pub(crate) use pacer_messaging_ops::msg_ops;
pub(crate) use pacer_messaging_ops::msg_writes;
pub mod plugins;
use pacer_config_ops::runner_ops;
pub(crate) use pacer_core_bridge::setup_effects_sync;
pub(crate) use pacer_task_ops::session_ops;
pub(crate) mod setup_doctor_sync;
pub(crate) use pacer_core_bridge::snapshot_sync;
pub(crate) mod doctor_fix;
pub(crate) mod enforcement_jobs;
pub(crate) mod runner_jobs;
pub(crate) mod signin_jobs;
pub(crate) mod status_runtime;
pub(crate) mod usage_jobs;
pub(crate) use pacer_core_bridge::task_review_sync;
use pacer_task_ops::snapshot_get_ops;
pub(crate) use pacer_task_ops::status_ops;
pub(crate) use pacer_task_ops::task_delegation_ops;
pub(crate) use pacer_task_ops::task_dismiss_ops;
use pacer_task_ops::task_review_ops;
pub(crate) use pacer_task_ops::task_send_ops;
pub(crate) mod assistant_turn_sync;
pub(crate) mod task_send_sync;
pub(crate) use pacer_core_bridge::task_stop_sync;
pub(crate) use pacer_core_bridge::task_wait_sync;
use pacer_task_ops::task_stop_ops;

pub use assistant_ops::assistant_stays_forwarded;
pub use dependency_writes::dependencies_waive_stays_forwarded;
pub(crate) use dispatch_lifecycle_sync::dispatch_lifecycle_stays_forwarded;
pub(crate) use host_check_clean_setup_ops::{host_stays_forwarded, needs_host_effects};
pub(crate) use host_read_ops::{needs_host_read_bridge, needs_host_read_injection};
pub use insights_ops::insights_stays_forwarded;
#[doc(hidden)]
pub use machine_identity::set_identity_platform_for_tests;
pub(crate) use msg_ops::{msg_answer_stays_forwarded, msg_stays_forwarded};
#[doc(hidden)]
pub use p8_bridge_ops::bridge_params as core_bridge_params;
pub(crate) fn needs_core_bridge(op: &str) -> bool {
    !matches!(op, "setup.check" | "setup.health") && p8_bridge_ops::needs_core_bridge(op)
}
pub use pacer_account_ops::account_stays_forwarded;
use pacer_config_ops::strategy_preview_ops;
#[doc(hidden)]
pub use pacer_discovery_ops::network::set_probe_outputs_for_tests;
pub use planning_ops::planning_stays_forwarded;

/// Re-exports that preserve the forward names for the per-area modules in [`forward`]
/// (the M3 gate counts the `*_stays_forwarded` names, and `config_ops_diff`
/// uses them as public API). The HTTP and stdio doors call [`forward::stays_forwarded`].
pub use forward::job::stays_forwarded as job_strategy_setup_stays_forwarded;
pub use forward::runner::stays_forwarded as runner_attention_stays_forwarded;
pub use forward::service::stays_forwarded as service_agent_stays_forwarded;
pub use forward::strategy::stays_forwarded as strategy_settings_stays_forwarded;
pub(crate) use session_ops::needs_session_probe;
pub(crate) use snapshot_get_ops::needs_snapshot_bridge;
pub(crate) use status_ops::needs_usage_broker;

/// The usage-broker parts params an op's request needs; `{}` asks for the active strategy's parts.
pub(crate) fn usage_broker_params(op: &str, params: &Value) -> Value {
    match op {
        "strategy.preview" => strategy_preview_ops::broker_params(params),
        _ => serde_json::json!({}),
    }
}

/// `mode.hold`, `routing.route` and `task.retry_options` inputs only TypeScript answers.
pub use forward::status::stays_forwarded as status_residue_stays_forwarded;
pub(crate) use task_dismiss_ops::workflow_hold_stays_forwarded;
pub(crate) use task_review_ops::needs_task_review_bridge;
pub(crate) use task_stop_ops::needs_task_stop_bridge;
pub(crate) use task_stop_ops::task_stop_native;

/// Operations whose core-off answer is native on every door (S1.11): wait and review, and the
/// attention actions (answer, dismiss and request-review take their own routes).
pub(crate) fn core_off_lifecycle(op: &str) -> bool {
    matches!(
        op,
        "task.wait" | "task.review" | "attention.dismiss" | "attention.snooze"
    )
}

#[allow(clippy::result_large_err)]
pub(crate) async fn core_off_lifecycle_call(
    ctx: &Ctx,
    op: &str,
    params: Value,
) -> Result<Value, pacer_foundation::api::CoreError> {
    match op {
        "task.wait" => pacer_task_ops::task_wait_ops::task_wait_native(ctx, params).await,
        "task.review" => {
            pacer_task_ops::task_review_native::task_review_core_off(ctx, params).await
        }
        _ => pacer_task_ops::attention_ops::attention_core_off(ctx, op, params).await,
    }
}

/// Operations a front door answers without a Core plugin channel (examples, parity tools).
pub fn registry(forward: &str) -> Registry<'static> {
    Registry::new(register::native_ops(), forward)
}

/// The `pacer` executable that runs the plugin start gate (`pacer _attempt-exec`): this
/// process when it is the pacer binary, none otherwise. The service then refuses to start
/// plugins (fail closed) and says so.
pub(crate) fn plugin_gate_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_str()?;
    // The acceptance harness runs a private copy of the seam build named `pacer-test-seams`.
    #[cfg(feature = "test-seams")]
    let named = stem == "pacer" || stem == "pacer-test-seams";
    #[cfg(not(feature = "test-seams"))]
    let named = stem == "pacer";
    named.then_some(exe)
}

/// What both front doors answer: [`registry`] plus the plugin operations, which
/// each door composes over its own private Core channel. `PACER_FORWARD_OPS`
/// (the `forward` list) keeps any of them, plugin ops included, in TypeScript.
pub fn service_registry(forward: &str) -> Registry<'static> {
    // The tool and command operations are the Rust registry's only when the TypeScript core
    // is off; with a core they stay in TypeScript. Both doors set the flag before this runs.
    static WITH_CORE: std::sync::OnceLock<Vec<NativeOp>> = std::sync::OnceLock::new();
    static CORE_OFF: std::sync::OnceLock<Vec<NativeOp>> = std::sync::OnceLock::new();
    let off = pacer_foundation::core_off::is_off();
    let build = || {
        let mut ops: Vec<NativeOp> = register::native_ops()
            .iter()
            .map(|op| NativeOp {
                name: op.name,
                call: op.call,
            })
            .chain(plugins::operations())
            .collect();
        if off {
            ops.extend(plugins::tool_operations());
        }
        ops
    };
    Registry::new(
        if off {
            CORE_OFF.get_or_init(build)
        } else {
            WITH_CORE.get_or_init(build)
        },
        forward,
    )
}

/// The ops a scoped caller (work grant or enforcement identity) answers natively with the core
/// off: the managed-dispatch lifecycle and the strict attempt's denial report (S1.14).
pub(crate) fn scoped_native(name: &str) -> bool {
    pacer_dispatch_ops::lifecycle_ops::LIFECYCLE_OPS.contains(&name)
        || name == "dispatch.enforcement.denied"
        // S5.6: a work grant's messages; its identity is the task the grant is bound to.
        || msg_ops::is_msg_caller_op(name)
        || matches!(name, "msg.policy" | "tree.status")
}

/// The forward list of a scoped session: everything except [`scoped_native`] while the core is
/// off, everything otherwise (the core alone authorizes a scoped session when it runs).
pub fn scoped_forward(core_off: bool) -> String {
    if !core_off {
        return "*".into();
    }
    service_registry("")
        .names()
        .into_iter()
        .filter(|name| !scoped_native(name))
        .collect::<Vec<_>>()
        .join(",")
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub async fn call_native(
    ctx: &Ctx,
    op: &NativeOp,
    params: Value,
    request_id: Option<&Value>,
    endpoint_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    broker_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    session_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    task_read_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    snapshot_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    host_read_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    core_bridge_sync: Option<pacer_foundation::api::OpFuture<'_>>,
    task_stop_probe: Option<Value>,
    task_stop_effects: Option<pacer_foundation::api::OpFuture<'_>>,
    task_review_probe: Option<Value>,
    task_review_effects: Option<pacer_foundation::api::OpFuture<'_>>,
) -> Result<Value, CoreError> {
    let mut host_read_bridge = host_read_sync;
    if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
        if let Some(id) = request_id {
            eprintln!("native {} {}", op.name, id);
        } else {
            eprintln!("native {}", op.name);
        }
    }
    if config_writes::endpoint_sync_required(op.name)
        && endpoint_sync.is_none()
        && !(op.name == "host.set" && host_read_bridge.is_some())
    {
        return Err(CoreError::new(
            pacer_foundation::api::Code::Unavailable,
            "endpoint synchronization bridge unavailable",
        ));
    }
    if needs_task_stop_bridge(op.name) && (task_stop_probe.is_none() || task_stop_effects.is_none())
    {
        return Err(CoreError::new(
            pacer_foundation::api::Code::Unavailable,
            "task stop bridge unavailable",
        ));
    }
    if needs_task_review_bridge(op.name)
        && (task_review_probe.is_none() || task_review_effects.is_none())
    {
        return Err(CoreError::new(
            pacer_foundation::api::Code::Unavailable,
            "task review bridge unavailable",
        ));
    }
    let mut host_set_alias: Option<String> = None;
    let result = if op.name == "host.set" {
        host_set_alias = Some(host_mut_ops::host_set_write(ctx, params).await?);
        Value::Null
    } else if op.name == "mode.hold" {
        engine_ops::mode_hold(ctx, params, broker_sync).await?
    } else if needs_usage_broker(op.name) {
        // A missing, legacy or invalid strategy is the more useful answer, before any reading.
        if matches!(op.name, "strategy.preview" | "runner.list") {
            pacer_config::strategy::load_strategy(&ctx.pacer_home)?;
        }
        let parts = broker_sync.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "usage broker bridge unavailable",
            )
        })?;
        match op.name {
            "limits.check" => status_ops::limits_check(ctx, params, parts.await?).await?,
            "routing.status" => status_ops::routing_status(ctx, params, parts.await?).await?,
            "routing.route" => status_ops::routing_route(ctx, params, parts).await?,
            "task.retry_options" => status_ops::task_retry_options(ctx, params, parts).await?,
            "strategy.preview" => {
                strategy_preview_ops::strategy_preview(ctx, params, parts).await?
            }
            "runner.list" => runner_ops::runner_list(ctx, params, parts).await?,
            _ => unreachable!("needs_usage_broker"),
        }
    } else if needs_snapshot_bridge(op.name) {
        let parts = snapshot_sync.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "snapshot probe bridge unavailable",
            )
        })?;
        match op.name {
            "snapshot.get" => snapshot_get_ops::snapshot_get(ctx, params, parts.await?).await?,
            "attention.dismiss" => attention_ops::attention_dismiss(ctx, params, parts).await?,
            "attention.snooze" => attention_ops::attention_snooze(ctx, params, parts).await?,
            _ => unreachable!("needs_snapshot_bridge"),
        }
    } else if needs_session_probe(op.name) {
        // Session probe and task reads are native; the bridge slots stay
        // positional until the bridge parameters are removed en bloc.
        let _ = (session_sync, task_read_sync);
        let probe = session_ops::native_session_probe_parts(ctx)?;
        match op.name {
            "task.list" => session_ops::task_list(ctx, params, probe).await?,
            _ => unreachable!("needs_session_probe"),
        }
    } else if needs_host_read_bridge(op.name) {
        let parts = host_read_bridge
            .take()
            .ok_or_else(|| {
                CoreError::new(
                    pacer_foundation::api::Code::Unavailable,
                    "host read bridge unavailable",
                )
            })?
            .await?;
        match op.name {
            "host.list" => host_read_ops::host_list(ctx, params, parts).await?,
            "host.get" => host_read_ops::host_get(ctx, params, parts).await?,
            _ => unreachable!("needs_host_read_bridge"),
        }
    } else if needs_task_stop_bridge(op.name) {
        let probe = task_stop_probe.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "task stop bridge unavailable",
            )
        })?;
        let effects = task_stop_effects.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "task stop effects bridge unavailable",
            )
        })?;
        match op.name {
            "task.stop" => task_stop_ops::task_stop(ctx, params, probe, effects).await?,
            _ => unreachable!("needs_task_stop_bridge"),
        }
    } else if needs_task_review_bridge(op.name) {
        let probe = task_review_probe.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "task review bridge unavailable",
            )
        })?;
        let effects = task_review_effects.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "task review effects bridge unavailable",
            )
        })?;
        match op.name {
            "task.review" => task_review_ops::task_review(ctx, params, probe, effects).await?,
            _ => unreachable!("needs_task_review_bridge"),
        }
    } else if op.name == "account.add" && core_bridge_sync.is_none() {
        // Without list parts an endpoint add still answers; a Claude or Codex add reports them missing.
        (op.call)(ctx, params).await?
    } else if needs_account_list_bridge(op.name) {
        let parts = core_bridge_sync.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "account list bridge unavailable",
            )
        })?;
        match op.name {
            "account.add" => pacer_account_ops::account_add_with_parts(ctx, params, parts).await?,
            _ => account_list_ops::account_list(ctx, params, parts).await?,
        }
    } else if op.name == "doctor.run" && pacer_foundation::core_off::is_off() {
        // No core to supply checks: the doctor crate's registry answers and stores the report.
        pacer_doctor::ops::doctor_run(ctx, params).await?
    } else if pacer_config_ops::desktop_update_ops::needs_update_bridge(op.name)
        && (core_bridge_sync.is_none()
            || pacer_desktop_update::ops::runtime(&ctx.pacer_home).is_some())
    {
        // With the core off (or a native runtime registered) the Rust state machine answers;
        // without a registered runtime the operation is unavailable, as in TypeScript.
        // The validated, strict params (`{op, params}` as the bridge would send them).
        let parsed =
            pacer_config_ops::desktop_update_ops::bridge_params(op.name, &params)?["params"].take();
        let home = ctx.pacer_home.clone();
        let name = op.name.to_owned();
        tokio::task::spawn_blocking(move || pacer_desktop_update::ops::call(&home, &name, &parsed))
            .await
            .map_err(|_| {
                CoreError::new(
                    pacer_foundation::api::Code::Internal,
                    "desktop update operation failed",
                )
            })??
    } else if needs_core_bridge(op.name) {
        let parsed = p8_bridge_ops::bridge_params(op.name, &params)?;
        let parts = core_bridge_sync.ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "core bridge unavailable",
            )
        })?;
        doctor_ops::run(ctx, op.name, &parsed, parts).await?
    } else if needs_host_effects(op.name) {
        host_check_clean_setup_ops::call(ctx, op.name, params, core_bridge_sync).await?
    } else {
        (op.call)(ctx, params).await?
    };
    // The post-write sync is skipped exactly when the pre-check waived it (core off), so a door
    // that always supplies the sink cannot report failure for a write that already happened.
    if config_writes::syncs_endpoints(op.name) && pacer_foundation::core_off::is_off() {
        // The render takes a blocking file lock: keep it off the async workers.
        let sync_ctx = ctx.clone();
        tokio::task::spawn_blocking(move || config_writes::sync_endpoints_native(&sync_ctx))
            .await
            .map_err(|_| {
                CoreError::new(
                    pacer_foundation::api::Code::Internal,
                    "endpoint configuration could not be written",
                )
            })??;
    }
    if config_writes::endpoint_sync_required(op.name)
        && let Some(sync) = endpoint_sync
    {
        sync.await.map_err(|mut error| {
            if op.name == "runner.remove" || op.name == "runner.add" {
                if error.code == pacer_foundation::api::Code::Internal {
                    error.code = pacer_foundation::api::Code::InvalidInput;
                }
                if error.hint.is_none() {
                    error.hint =
                        Some("Check the runner id, account and host configuration.".into());
                }
            }
            error
        })?;
    }
    let result = if let Some(alias) = host_set_alias {
        let parts = host_read_bridge
            .take()
            .ok_or_else(|| {
                CoreError::new(
                    pacer_foundation::api::Code::Unavailable,
                    "host read bridge unavailable",
                )
            })?
            .await?;
        host_mut_ops::host_set_summary(parts, &alias)?
    } else {
        result
    };
    config_writes::finish(ctx, op.name, &result)?;
    Ok(result)
}

#[cfg(test)]
mod tests;
