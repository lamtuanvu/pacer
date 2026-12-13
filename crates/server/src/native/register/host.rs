#![allow(clippy::result_large_err)] // CoreError is the shared operation ABI.
use pacer_config_ops::{host_mut_ops, host_read_ops};
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "host.suggest",
            call: host_read_ops::host_suggest,
        },
        NativeOp {
            name: "host.list",
            call: pacer_remote::list,
        },
        NativeOp {
            name: "host.get",
            call: host_get,
        },
        NativeOp {
            name: "host.add",
            call: host_mut_ops::host_add,
        },
        NativeOp {
            name: "host.set",
            call: pacer_remote::set,
        },
        NativeOp {
            name: "host.remove",
            call: host_mut_ops::host_remove,
        },
        NativeOp {
            name: "host.repo.map",
            call: host_mut_ops::host_repo_map,
        },
        NativeOp {
            name: "host.account.add",
            call: host_mut_ops::host_account_add,
        },
        NativeOp {
            name: "host.check",
            call: host_check,
        },
        NativeOp {
            name: "host.clean",
            call: host_clean,
        },
        NativeOp {
            name: "host.repo.setup",
            call: host_setup,
        },
        NativeOp {
            name: "host.terminal",
            call: host_terminal,
        },
    ]
}

fn host_get(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move {
        let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)?;
        let runtime = super::super::usage_jobs::status()?;
        let status = pacer_status::compute::compute_status(
            ctx,
            &strategy,
            &pacer_status::compute::StatusOptions {
                read_only: true,
                ..Default::default()
            },
            &runtime,
        )
        .await?;
        pacer_remote::get(ctx, params, &status).await
    })
}

fn host_check(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(pacer_remote::call(ctx, "host.check", params))
}
fn host_clean(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(pacer_remote::call(ctx, "host.clean", params))
}
fn host_setup(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(pacer_remote::call(ctx, "host.repo.setup", params))
}
fn host_terminal(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(terminal(ctx, params, false))
}
pub(crate) async fn terminal(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
    app: bool,
) -> Result<serde_json::Value, pacer_foundation::api::CoreError> {
    use pacer_session_ops::opener::{
        NativeTerminalOpener, OpenTarget, TerminalOpener, TerminalRequest,
    };
    pacer_config_ops::host_check_clean_setup_ops::admit(ctx, "host.terminal", &params)?;
    let alias = params["alias"].as_str().unwrap_or("");
    let opened = NativeTerminalOpener
        .open(
            ctx,
            TerminalRequest {
                argv: pacer_remote::terminal_argv(ctx, alias, app)?,
                env: Default::default(),
                title: format!("SSH {alias}"),
                target: if app {
                    OpenTarget::Builtin
                } else {
                    OpenTarget::Auto
                },
                worktree: None,
                request_id: params["request_id"].as_str().map(str::to_owned),
            },
        )
        .await?;
    serde_json::to_value(opened).map_err(|e| {
        pacer_foundation::api::CoreError::new(pacer_foundation::api::Code::Internal, e.to_string())
    })
}
