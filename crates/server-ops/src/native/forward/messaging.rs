use pacer_foundation::Ctx;
use serde_json::Value;

/// The `msg.*` callers and live answer delivery stay with the TypeScript core's
/// identities and session state (S5.6).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::msg_stays_forwarded(op, ctx)
        || crate::native::msg_answer_stays_forwarded(op, ctx, params)
}
