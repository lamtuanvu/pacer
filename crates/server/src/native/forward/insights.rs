use pacer_foundation::Ctx;
use serde_json::Value;

/// Insights inputs the TypeScript core computes.
pub fn stays_forwarded(_ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::insights_stays_forwarded(op, params)
}
