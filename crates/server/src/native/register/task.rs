use pacer_foundation::api::NativeOp;
use pacer_task_ops::{
    attention_ops, lifecycle_ops, session_lifecycle_ops, session_ops, snapshot_get_ops,
    task_delegation_ops, task_diff_ops, task_dismiss_ops, task_get_ops, task_reads,
    task_review_ops, task_send_ops, task_stop_ops, task_wait_ops,
};

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "activity.list",
            call: task_reads::activity_list,
        },
        NativeOp {
            name: "task.log",
            call: task_reads::task_log,
        },
        NativeOp {
            name: "task.prune",
            call: task_reads::task_prune,
        },
        NativeOp {
            name: "task.restore",
            call: task_reads::task_restore,
        },
        NativeOp {
            name: "task.list",
            call: session_ops::task_list_stub,
        },
        NativeOp {
            name: "task.get",
            call: task_get_ops::task_get_stub,
        },
        NativeOp {
            name: "task.attach",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "task.session",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "task.takeover",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "task.hand_back",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "snapshot.get",
            call: snapshot_get_ops::snapshot_get_stub,
        },
        NativeOp {
            name: "attention.dismiss",
            call: attention_ops::attention_stub,
        },
        NativeOp {
            name: "attention.snooze",
            call: attention_ops::attention_stub,
        },
        NativeOp {
            name: "task.request_review",
            call: lifecycle_ops::task_request_review,
        },
        NativeOp {
            name: "task.stop",
            call: task_stop_ops::task_stop_stub,
        },
        NativeOp {
            name: "task.send",
            call: task_send_ops::task_send_stub,
        },
        NativeOp {
            name: "task.delegate",
            call: task_delegation_ops::task_delegation_stub,
        },
        NativeOp {
            name: "task.retry",
            call: task_delegation_ops::task_delegation_stub,
        },
        NativeOp {
            name: "task.retry_all",
            call: task_delegation_ops::task_delegation_stub,
        },
        NativeOp {
            name: "task.answer",
            call: task_delegation_ops::task_delegation_stub,
        },
        NativeOp {
            name: "task.ask",
            call: task_delegation_ops::task_delegation_stub,
        },
        NativeOp {
            name: "doctor.fix.delegate",
            call: task_delegation_ops::task_delegation_stub,
        },
        NativeOp {
            name: "task.wait",
            call: task_wait_ops::task_wait,
        },
        NativeOp {
            name: "task.review",
            call: task_review_ops::task_review_stub,
        },
        NativeOp {
            name: "task.dismiss",
            call: task_dismiss_ops::task_dismiss_stub,
        },
        NativeOp {
            name: "task.diff",
            call: task_diff_ops::task_diff_op,
        },
    ]
}
