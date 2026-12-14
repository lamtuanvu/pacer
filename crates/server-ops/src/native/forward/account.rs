use pacer_foundation::Ctx;
use serde_json::Value;

/// Account inputs whose endpoints only TypeScript lists.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::account_stays_forwarded(ctx, op, params)
}
