//! The short-lived CLI registry has no service status loop. Read through the same
//! native status parts on demand, as the core-off service does; a running service's
//! clients still use its shared broker and cache through the normal door.
use pacer_foundation::{Ctx, api::OpFuture};
use pacer_status::{compute::StatusRuntime, usage::PluginDoor};
use serde_json::{Value, json};
fn runtime() -> StatusRuntime {
    let door: std::sync::Arc<dyn PluginDoor> = pacer_status::readers::BuiltinDoor::new();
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
