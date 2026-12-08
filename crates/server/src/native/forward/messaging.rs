use pacer_foundation::Ctx;
use serde_json::Value;

/// Project messaging reads, the `msg.*` callers and live answer delivery stay
/// with the TypeScript core's project reader, identities and session state.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::project_messaging_stays_forwarded(ctx, op, params)
        || crate::native::msg_stays_forwarded(op, ctx)
        || crate::native::msg_answer_stays_forwarded(op, ctx, params)
}
