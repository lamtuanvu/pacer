use pacer_config_ops::{doctor_ops, setup_ops};
use pacer_foundation::api::NativeOp;

static OPS: &[NativeOp] = &[
    NativeOp {
        name: "setup.check",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "setup.health",
        call: doctor_ops::setup_health_stub,
    },
    NativeOp {
        name: "doctor.run",
        call: doctor_ops::doctor_run_stub,
    },
    NativeOp {
        name: setup_ops::ops()[0].name,
        call: setup_ops::ops()[0].call,
    },
];

pub(crate) fn ops() -> &'static [NativeOp] {
    OPS
}
