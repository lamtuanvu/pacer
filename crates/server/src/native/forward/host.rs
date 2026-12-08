use pacer_foundation::Ctx;
use serde_json::Value;

/// Host operation inputs whose effects only the TypeScript core owns.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::host_stays_forwarded(ctx, op, params)
}
