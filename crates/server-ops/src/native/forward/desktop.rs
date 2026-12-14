use pacer_foundation::Ctx;
use serde_json::Value;

/// No desktop operation stays forwarded: the retired ones answer a fixed refusal natively.
pub fn stays_forwarded(_ctx: &Ctx, _op: &str, _params: &Value) -> bool {
    false
}
