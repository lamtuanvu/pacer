use pacer_foundation::Ctx;
use serde_json::Value;

/// Canvas report workers stay with the TypeScript core until S6.C6 (see
/// `client_ops::client_stays_forwarded`); everything else in `client.*` is native.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    pacer_machine_ops::client_ops::client_stays_forwarded(ctx, op, params)
}
