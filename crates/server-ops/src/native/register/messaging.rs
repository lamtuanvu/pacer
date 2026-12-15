use pacer_foundation::api::NativeOp;
use pacer_messaging_ops::{msg_ops, msg_writes};

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "msg.inbox",
            call: msg_ops::msg_inbox,
        },
        NativeOp {
            name: "msg.log",
            call: msg_ops::msg_log,
        },
        NativeOp {
            name: "msg.read",
            call: msg_ops::msg_read,
        },
        NativeOp {
            name: "msg.policy",
            call: msg_ops::msg_policy,
        },
        NativeOp {
            name: "tree.status",
            call: msg_ops::tree_status,
        },
        NativeOp {
            name: "msg.send",
            call: msg_writes::bridge_stub,
        },
        NativeOp {
            name: "msg.wait",
            call: msg_writes::bridge_stub,
        },
        NativeOp {
            name: "msg.confirm",
            call: msg_writes::bridge_stub,
        },
        NativeOp {
            name: "msg.close",
            call: msg_writes::bridge_stub,
        },
    ]
}
