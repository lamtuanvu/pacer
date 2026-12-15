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
            call: ask,
        },
        NativeOp {
            name: "doctor.fix.delegate",
            call: task_delegation_ops::task_delegation_stub,
        },
    ]
}

fn ask(
    ctx: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move {
        match task_delegation_ops::admit(ctx, "task.ask", &params)? {
            task_delegation_ops::Admission::Native(value) => Ok(value),
            task_delegation_ops::Admission::Core => Err(pacer_foundation::api::CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "task.ask is owned by the TypeScript core",
            )),
        }
    })
}
