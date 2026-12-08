use pacer_foundation::api::NativeOp;
use pacer_task_ops::terminal_ops;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "terminal.list",
            call: terminal_ops::terminal_stub,
        },
        NativeOp {
            name: "terminal.create",
            call: terminal_ops::terminal_stub,
        },
        NativeOp {
            name: "terminal.rename",
            call: terminal_ops::terminal_stub,
        },
        NativeOp {
            name: "terminal.close",
            call: terminal_ops::terminal_stub,
        },
    ]
}
