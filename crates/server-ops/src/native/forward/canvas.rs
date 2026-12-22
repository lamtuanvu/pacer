use pacer_foundation::Ctx;
use serde_json::Value;

pub fn stays_forwarded(_ctx: &Ctx, op: &str, _params: &Value) -> bool {
    matches!(
        op,
        "canvas.board.screenshot"
            | "canvas.attach"
            | "canvas.detach"
            | "canvas.comment.add"
            | "canvas.comment.reply"
            | "canvas.comment.list"
            | "canvas.comment.setState"
            | "canvas.comment.send"
            | "canvas.comment.wait"
            | "canvas.board.report"
            | "canvas.check.run"
            | "canvas.finding.list"
            | "canvas.project.open"
            | "canvas.project.create"
            | "canvas.project.close"
            | "canvas.project.get"
            | "canvas.project.list"
            | "canvas.project.set"
            | "canvas.project.export"
            | "canvas.board.get"
            | "canvas.board.list"
            | "canvas.board.set"
            | "canvas.board.remove"
            | "canvas.board.revisions"
            | "canvas.board.restore"
            | "canvas.kind.list"
            | "canvas.kind.enable"
            | "canvas.kind.disable"
            | "canvas.kind.start"
            | "canvas.kind.build"
            | "canvas.url.report"
    ) && !pacer_foundation::core_off::is_off()
}
