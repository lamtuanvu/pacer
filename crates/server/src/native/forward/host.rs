use pacer_foundation::Ctx;
use serde_json::Value;

/// Host effects answer owner calls and scoped refusals natively.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::host_stays_forwarded(ctx, op, params)
}
