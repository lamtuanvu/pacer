use pacer_config_ops::limits_refresh_ops;
use pacer_foundation::api::NativeOp;
use pacer_task_ops::status_ops;

static OPS: &[NativeOp] = &[
    NativeOp {
        name: status_ops::ops()[0].name,
        call: status_ops::ops()[0].call,
    },
    NativeOp {
        name: "limits.refresh",
        call: limits_refresh_ops::limits_refresh,
    },
    NativeOp {
        name: status_ops::ops()[1].name,
        call: status_ops::ops()[1].call,
    },
    NativeOp {
        name: status_ops::ops()[2].name,
        call: status_ops::ops()[2].call,
    },
    NativeOp {
        name: status_ops::ops()[3].name,
        call: status_ops::ops()[3].call,
    },
];

pub(crate) fn ops() -> &'static [NativeOp] {
    OPS
}
