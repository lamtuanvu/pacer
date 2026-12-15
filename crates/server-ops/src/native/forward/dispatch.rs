use pacer_foundation::Ctx;
use serde_json::Value;

/// A plugin decision engine, the one dispatch input that goes to the TypeScript core (with the
/// core on only; see [`pacer_dispatch_ops::preview_ops::stays_forwarded`]).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::preview_ops::stays_forwarded(ctx, op, params)
}
