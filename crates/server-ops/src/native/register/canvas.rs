use pacer_foundation::api::NativeOp;
pub(crate) fn ops() -> &'static [NativeOp] {
    pacer_canvas::watch::register_holds();
    &[
        NativeOp {
            name: "canvas.kind.list",
            call: crate::native::canvas_kinds::list,
        },
        NativeOp {
            name: "canvas.kind.enable",
            call: crate::native::canvas_kinds::enable,
        },
        NativeOp {
            name: "canvas.kind.disable",
            call: crate::native::canvas_kinds::disable,
        },
        NativeOp {
            name: "canvas.kind.start",
            call: crate::native::canvas_kinds::start,
        },
        NativeOp {
            name: "canvas.kind.build",
            call: crate::native::canvas_kinds::build,
        },
        NativeOp {
            name: "canvas.url.report",
            call: crate::native::canvas_kinds::url_report,
        },
        NativeOp {
            name: "canvas.board.screenshot",
            call: pacer_canvas::ops::board_screenshot_unavailable,
        },
        NativeOp {
            name: "canvas.comment.send",
            call: pacer_canvas::delivery_host::send,
        },
        NativeOp {
            name: "canvas.attach",
            call: pacer_canvas::attach::attach_op,
        },
        NativeOp {
            name: "canvas.detach",
            call: pacer_canvas::attach::detach_op,
        },
        NativeOp {
            name: "canvas.comment.wait",
            call: pacer_canvas::wait::wait,
        },
        NativeOp {
            name: "canvas.comment.add",
            call: pacer_canvas::comment_ops::add,
        },
        NativeOp {
            name: "canvas.comment.reply",
            call: pacer_canvas::comment_ops::reply,
        },
        NativeOp {
            name: "canvas.comment.list",
            call: pacer_canvas::comment_ops::list,
        },
        NativeOp {
            name: "canvas.comment.setState",
            call: pacer_canvas::comment_ops::set_state,
        },
        NativeOp {
            name: "canvas.board.report",
            call: pacer_canvas::ops::board_report,
        },
        NativeOp {
            name: "canvas.check.run",
            call: pacer_canvas::ops::check_run,
        },
        NativeOp {
            name: "canvas.finding.list",
            call: pacer_canvas::ops::finding_list,
        },
        NativeOp {
            name: "canvas.project.open",
            call: pacer_canvas::ops::project_open,
        },
        NativeOp {
            name: "canvas.project.create",
            call: pacer_canvas::ops::project_create,
        },
        NativeOp {
            name: "canvas.project.close",
            call: pacer_canvas::ops::project_close,
        },
        NativeOp {
            name: "canvas.project.get",
            call: pacer_canvas::ops::project_get,
        },
        NativeOp {
            name: "canvas.project.list",
            call: pacer_canvas::ops::project_list,
        },
        NativeOp {
            name: "canvas.project.set",
            call: pacer_canvas::ops::project_set,
        },
        NativeOp {
            name: "canvas.project.export",
            call: pacer_canvas::ops::project_export,
        },
        NativeOp {
            name: "canvas.board.get",
            call: pacer_canvas::ops::board_get,
        },
        NativeOp {
            name: "canvas.board.list",
            call: pacer_canvas::ops::board_list,
        },
        NativeOp {
            name: "canvas.board.set",
            call: pacer_canvas::ops::board_set,
        },
        NativeOp {
            name: "canvas.board.remove",
            call: pacer_canvas::ops::board_remove,
        },
        NativeOp {
            name: "canvas.board.revisions",
            call: pacer_canvas::ops::board_revisions,
        },
        NativeOp {
            name: "canvas.board.restore",
            call: pacer_canvas::ops::board_restore,
        },
    ]
}
