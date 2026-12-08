use pacer_foundation::Ctx;
use serde_json::Value;

/// Dispatch planning inputs only TypeScript loads.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::planning_stays_forwarded(ctx, op, params)
}
