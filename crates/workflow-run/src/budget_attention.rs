//! Compatibility adapter to the extracted orchestration domain.
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::Value;
pub fn derive(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    pacer_workflow_orchestration::budget_attention::derive::<crate::orchestration_ports::Owner>(ctx)
}
