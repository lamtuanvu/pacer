use pacer_foundation::Ctx;
use serde_json::Value;

/// `config.set` with a changed planner stays on the TypeScript path.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    op == "config.set" && crate::native::config_set_stays_forwarded(ctx, params)
}
