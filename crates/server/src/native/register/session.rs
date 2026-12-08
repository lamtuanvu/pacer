use pacer_foundation::api::NativeOp;
use pacer_task_ops::{session_context_ops, session_lifecycle_ops};

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "session.context",
            call: session_context_ops::session_context,
        },
        NativeOp {
            name: "session.create",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.resume",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.end",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.prepare",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.draft.create",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.file.read",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.attachment.prepare",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.agent.create",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.agent.list",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.agent.get",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.agent.end",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.agent.retry",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
        NativeOp {
            name: "session.agent.resume",
            call: session_lifecycle_ops::session_lifecycle_stub,
        },
    ]
}
