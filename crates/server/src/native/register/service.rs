use pacer_foundation::{
    Ctx,
    api::{NativeOp, OpFuture},
};
use pacer_install::{agent_ops as agent_ops_mod, install_ops};
use pacer_planners::detect::agent_detect;
use pacer_update::{apply, handover, onboarding, service_status, update_check};

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "service.status",
            call: service_status_with_runtime,
        },
        NativeOp {
            name: "update.check",
            call: update_check,
        },
        NativeOp {
            name: "agent.detect",
            call: agent_detect,
        },
        NativeOp {
            name: "service.install",
            call: install_ops::service_install_stub,
        },
        NativeOp {
            name: "update.apply",
            call: apply::update_apply_stub,
        },
        NativeOp {
            name: "service.handover",
            call: handover::handover_effect_stub,
        },
        NativeOp {
            name: "service.work",
            call: handover::handover_effect_stub,
        },
        NativeOp {
            name: "onboarding.try",
            call: onboarding::onboarding_effect_stub,
        },
        NativeOp {
            name: "agent.preview",
            call: agent_ops_mod::agent_effects_stub,
        },
        NativeOp {
            name: "agent.connect",
            call: agent_ops_mod::agent_effects_stub,
        },
        NativeOp {
            name: "agent.undo",
            call: agent_ops_mod::agent_effects_stub,
        },
        NativeOp {
            name: "agent.disconnect",
            call: agent_ops_mod::agent_effects_stub,
        },
    ]
}

/// `service.status` plus `runtime`: the background loops' health as the serving process last
/// wrote it (`state/background-worker.json` core-off). Absent when no service has written one.
fn service_status_with_runtime(ctx: &Ctx, params: serde_json::Value) -> OpFuture<'_> {
    Box::pin(async move {
        let mut status = service_status(ctx, params).await?;
        let core_off = pacer_foundation::core_off::is_off();
        if let Some(health) = pacer_runtime::read_health(&ctx.pacer_home, core_off).await
            && let Some(fields) = status.as_object_mut()
        {
            fields.insert("runtime".into(), health);
        }
        Ok(status)
    })
}
