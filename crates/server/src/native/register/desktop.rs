use pacer_foundation::api::NativeOp;
use pacer_update::desktop_reconcile_ops;

static OPS: &[NativeOp] = &[
    NativeOp {
        name: "desktop.capture.register",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.capture.targets",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.capture.request",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.capture.claim",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.capture.complete",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.capture.result",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.status",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.check",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.download",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.restart",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.cancel",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.adopt",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.adoptCancel",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: "desktop.update.configure",
        call: crate::native::p8_bridge_ops::bridge_stub,
    },
    NativeOp {
        name: desktop_reconcile_ops::ops()[0].name,
        call: desktop_reconcile_ops::ops()[0].call,
    },
    NativeOp {
        name: desktop_reconcile_ops::ops()[1].name,
        call: desktop_reconcile_ops::ops()[1].call,
    },
    NativeOp {
        name: desktop_reconcile_ops::ops()[2].name,
        call: desktop_reconcile_ops::ops()[2].call,
    },
];

pub(crate) fn ops() -> &'static [NativeOp] {
    OPS
}
