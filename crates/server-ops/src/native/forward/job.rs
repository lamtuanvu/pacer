use pacer_foundation::Ctx;
use serde_json::Value;

/// Setup inputs that only TypeScript reproduces (the `job.*` operations are native).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "strategy.build" | "executor.setup.candidates" | "setup.init" => {
            pacer_config_ops::setup_effects::setup_stays_forwarded(ctx, op, params)
        }
        _ => false,
    }
}
