use pacer_foundation::api::NativeOp;
use pacer_install::{agent_detect, agent_ops as agent_ops_mod, install_ops};
use pacer_update::{apply, handover, onboarding, service_status, update_check};

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "service.status",
            call: service_status,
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
