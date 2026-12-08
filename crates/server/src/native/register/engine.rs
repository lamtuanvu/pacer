use pacer_config_ops::engine_ops;
use pacer_foundation::api::NativeOp;

static OPS: &[NativeOp] = &[
    NativeOp {
        name: engine_ops::ops()[0].name,
        call: engine_ops::ops()[0].call,
    },
    NativeOp {
        name: engine_ops::ops()[1].name,
        call: engine_ops::ops()[1].call,
    },
    NativeOp {
        name: engine_ops::ops()[2].name,
        call: engine_ops::ops()[2].call,
    },
    NativeOp {
        name: engine_ops::ops()[3].name,
        call: engine_ops::ops()[3].call,
    },
    NativeOp {
        name: engine_ops::ops()[4].name,
        call: engine_ops::ops()[4].call,
    },
];

pub(crate) fn ops() -> &'static [NativeOp] {
    OPS
}
