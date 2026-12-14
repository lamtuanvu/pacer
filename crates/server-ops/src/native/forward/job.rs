use pacer_foundation::Ctx;
use serde_json::Value;

/// `job.*` and setup inputs that only TypeScript reproduces.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "strategy.build" | "executor.setup.candidates" | "setup.init" => {
            pacer_config_ops::setup_effects::setup_stays_forwarded(ctx, op, params)
        }
        _ => pacer_task_ops::job_ops::job_stays_forwarded(ctx, op, params),
    }
}
