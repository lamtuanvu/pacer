use pacer_foundation::api::NativeOp;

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
];

/// The desktop operations plus the eight retired ones (`desktop.reconcile.*`, `apps.*`), which
/// answer the fixed refusal.
pub(crate) fn ops() -> &'static [NativeOp] {
    static ALL: std::sync::OnceLock<Vec<NativeOp>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        OPS.iter()
            .chain(pacer_install::retired::ops())
            .map(|op| NativeOp {
                name: op.name,
                call: op.call,
            })
            .collect()
    })
}
