use pacer_foundation::Ctx;
use serde_json::Value;

/// A workflow review may hold a task these operations dismiss, archive or clean:
/// only Core knows which, so it takes them when a workflow could be involved.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::workflow_hold_stays_forwarded(ctx, op, params)
}
