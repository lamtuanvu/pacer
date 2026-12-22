//! `canvas.kind.*` and `canvas.url.report` (`pacer-canvas-kinds`), with the door's own way to start a run.
use pacer_canvas_kinds::{Runs, StartRequest};
use pacer_foundation::{
    Ctx,
    api::{CoreError, OpFuture},
};
use serde_json::Value;

/// Starts runs as `run.start` does, for the person who asked.
struct DoorRuns;

impl Runs for DoorRuns {
    fn start<'a>(&'a self, ctx: &'a Ctx, request: StartRequest) -> OpFuture<'a> {
        Box::pin(async move {
            let input = pacer_workflow_run::service::StartInput {
                workflow: request.workflow,
                repo: request.repo,
                brief: request.brief,
                title: request.title,
                origin: Some("human".into()),
                seed: request.seed,
                ..Default::default()
            };
            pacer_workflow_run::ops::start_for_caller(ctx, input).await
        })
    }

    fn row(&self, ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
        pacer_workflow_run::ops::run_row(ctx, id)
    }
}

pub(crate) fn list(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(pacer_canvas_kinds::kind_list(ctx, params))
}
pub(crate) fn enable(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(pacer_canvas_kinds::kind_enable(ctx, params))
}
pub(crate) fn disable(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(pacer_canvas_kinds::kind_disable(ctx, params))
}
pub(crate) fn start(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { pacer_canvas_kinds::kind_start(ctx, params, &DoorRuns).await })
}
pub(crate) fn build(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { pacer_canvas_kinds::kind_build(ctx, params, &DoorRuns).await })
}
pub(crate) fn url_report(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(pacer_canvas_kinds::url_report(ctx, params))
}
