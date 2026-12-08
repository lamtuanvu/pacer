use pacer_foundation::Ctx;
use serde_json::Value;

/// `terminal.*` inputs whose registry files only TypeScript reads faithfully.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::terminal_ops::stays_forwarded(ctx, op, params)
}
