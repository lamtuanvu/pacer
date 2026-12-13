use pacer_foundation::Ctx;
use serde_json::Value;

pub fn stays_forwarded(_ctx: &Ctx, op: &str, _params: &Value) -> bool {
    matches!(
        op,
        "canvas.board.report"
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
    ) && !pacer_foundation::core_off::is_off()
}
