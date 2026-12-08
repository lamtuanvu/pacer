use pacer_foundation::Ctx;
use serde_json::Value;

/// Client registration and control inputs only TypeScript records.
pub fn stays_forwarded(ctx: &Ctx, op: &str, _params: &Value) -> bool {
    crate::native::client_stays_forwarded(ctx, op)
}
