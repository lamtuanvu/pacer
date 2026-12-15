use pacer_foundation::api::NativeOp;
use pacer_setup::{doctor_ops, setup_ops};

static OPS: &[NativeOp] = &[
    NativeOp {
        name: "setup.check",
        call: pacer_setup::facts::setup_check,
    },
    NativeOp {
        name: "setup.health",
        call: doctor_ops::setup_health_native,
    },
    NativeOp {
        name: "doctor.run",
        call: doctor_ops::doctor_run_stub,
    },
    NativeOp {
        name: "setup.skip",
        call: setup_ops::setup_skip,
    },
    NativeOp {
        name: setup_ops::ops()[0].name,
        call: setup_ops::ops()[0].call,
    },
];

pub(crate) fn ops() -> &'static [NativeOp] {
    OPS
}

pub(crate) fn onboarding_try(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    pacer_setup::onboarding::try_delegation(ctx, params, submit)
}
fn submit(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move { pacer_task_ops::task_delegation_ops::submit_onboarding(ctx, params) })
}
