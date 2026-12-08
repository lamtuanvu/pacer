use pacer_foundation::Ctx;
use serde_json::Value;

/// LAN discovery inputs whose effects only the TypeScript core owns.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    crate::native::discovery_stays_forwarded(ctx, op, params)
}
