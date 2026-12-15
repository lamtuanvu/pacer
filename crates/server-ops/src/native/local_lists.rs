//! The short-lived CLI registry has no service status loop. Read through the same
//! native status parts on demand, as the core-off service does; a running service's
//! clients still use its shared broker and cache through the normal door.
use pacer_foundation::{Ctx, api::OpFuture};
use pacer_status::{compute::StatusRuntime, usage::PluginDoor};
use serde_json::{Value, json};
fn runtime() -> StatusRuntime {
    let door: std::sync::Arc<dyn PluginDoor> = pacer_status::readers::BuiltinDoor::new();
    // The provider exclusions every status read applies, as the serving runtime installs them.
    super::status_runtime::install_exclusions();
    StatusRuntime {
        usage: pacer_status::usage::NativeUsage::new(door.clone()),
        door,
        login: pacer_status::login_path::LoginPaths::new(),
        activity: pacer_status::activity::ActivityRebuilds::new(),
    }
}
pub(crate) fn account_list(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let rt = runtime();
        pacer_account_ops::account_list_ops::account_list(
            ctx,
            p,
            Box::pin(pacer_status::parts::account_list_parts(ctx, &rt)),
        )
        .await
    })
}
pub(crate) fn runner_list(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let rt = runtime();
        pacer_config_ops::runner_ops::runner_list(
            ctx,
            p,
            Box::pin(pacer_status::parts::broker_parts(ctx, json!({}), &rt)),
        )
        .await
    })
}

/// The status runtime of a process with no service, kept for the rest of the process so the
/// usage broker's memo is shared by the reads of one command.
pub(crate) fn shared_runtime() -> std::sync::Arc<StatusRuntime> {
    static LOCAL: std::sync::OnceLock<std::sync::Arc<StatusRuntime>> = std::sync::OnceLock::new();
    std::sync::Arc::clone(LOCAL.get_or_init(|| std::sync::Arc::new(runtime())))
}

/// `dispatch.preview` and `dispatch.explain` with no service: the same read the service makes,
/// over the cache-only usage parts and the dispatch parts computed here.
pub(crate) fn dispatch_preview<'a>(ctx: &'a Ctx, op: &'static str, p: Value) -> OpFuture<'a> {
    Box::pin(async move {
        let mut bridge = super::preview_bridge::HttpBridge {
            ctx: ctx.clone(),
            status: shared_runtime(),
        };
        super::preview_ops::dispatch_preview(ctx, op, p, &mut bridge).await
    })
}
pub(crate) fn dispatch_preview_op(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    dispatch_preview(ctx, "dispatch.preview", p)
}
pub(crate) fn dispatch_explain_op(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    dispatch_preview(ctx, "dispatch.explain", p)
}
