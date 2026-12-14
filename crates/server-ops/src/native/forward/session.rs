use pacer_foundation::Ctx;
use serde_json::Value;

/// Session lifecycle inputs Core owns for admission and state.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::session_lifecycle_stays_forwarded(ctx, op, params)
}
