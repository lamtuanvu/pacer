use pacer_foundation::api::NativeOp;
use pacer_session_ops::terminal_ops;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "terminal.list",
            call: terminal_ops::terminal_list,
        },
        NativeOp {
            name: "terminal.create",
            call: terminal_ops::terminal_create,
        },
        NativeOp {
            name: "terminal.rename",
            call: terminal_ops::terminal_rename,
        },
        NativeOp {
            name: "terminal.close",
            call: terminal_ops::terminal_close,
        },
    ]
}
