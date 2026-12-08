use pacer_foundation::Ctx;
use serde_json::Value;

/// Desktop reconciliation inputs whose state only the TypeScript core holds.
pub fn stays_forwarded(_ctx: &Ctx, op: &str, _params: &Value) -> bool {
    crate::native::desktop_reconcile_stays_forwarded(op)
}
