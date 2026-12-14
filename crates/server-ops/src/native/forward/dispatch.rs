use pacer_foundation::Ctx;
use serde_json::Value;

/// Dispatch dependency waives, lifecycle inputs, previews and enforcement
/// that only the TypeScript dispatch engine owns.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::dependencies_waive_stays_forwarded(op, params)
        || crate::native::dispatch_lifecycle_stays_forwarded(ctx, op, params)
        || crate::native::dispatch_preview_stays_forwarded(ctx, op, params)
        || crate::native::dispatch_enforcement_stays_forwarded(ctx, op, params)
}
