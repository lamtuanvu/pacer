//! Native Core effects of `strategy.build`: the rendered live status and the planner terminal.
//! Both used to be asked of the TypeScript core through `/_internal/setup-effects`; this answers
//! them in process so the op works with the core off. Every other effect kind (the endpoint
//! probes and the Ollama request of `setup.init`) still goes to the inner bridge.
use pacer_config::strategy::load_strategy;
use pacer_config_ops::setup_effects::SetupEffects;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_status::{
    compute::{StatusOptions, StatusRuntime, compute_status},
    render_text::render_text,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) struct PlannerEffects<'a> {
    pub inner: &'a mut dyn SetupEffects,
    pub ctx: Ctx,
    /// The door's status runtime; `None` leaves `status_text` to the inner bridge (the stdio
    /// door with a core, whose plugin frames only its input loop can pump).
    pub status: Option<Arc<StatusRuntime>>,
}

impl SetupEffects for PlannerEffects<'_> {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            match (request["kind"].as_str(), &self.status) {
                (Some("status_text"), Some(runtime)) => {
                    let strategy = load_strategy(&self.ctx.pacer_home)
                        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
                    let status =
                        compute_status(&self.ctx, &strategy, &StatusOptions::default(), runtime)
                            .await?;
                    let zone = self.ctx.env.get("TZ").map(String::as_str);
                    Ok(json!({"text": render_text(&status, zone)}))
                }
                (Some("strategy_terminal"), _) => {
                    pacer_session_ops::planner::open_planner_terminal(&self.ctx, &request).await
                }
                _ => self.inner.call(request).await,
            }
        })
    }
}
