//! The delegation operations. The front doors run `task_delegation_ops::admit` first: it
//! refuses by caller role, validates, and answers natively when the core is off.
use pacer_foundation::api::NativeOp;
use pacer_task_ops::task_delegation_ops;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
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
    ]
}
