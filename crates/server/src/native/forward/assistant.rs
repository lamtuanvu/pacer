use pacer_foundation::Ctx;
use serde_json::Value;

/// Assistant inputs whose live turns only the TypeScript core serves.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::assistant_stays_forwarded(ctx, op, params)
}
