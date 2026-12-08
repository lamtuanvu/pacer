use pacer_foundation::Ctx;
use serde_json::Value;

/// `job.*` and `executor.setup.models` inputs that only TypeScript reproduces.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "executor.setup.models" => {
            pacer_config_ops::executor_setup_ops::executor_setup_models_stays_forwarded(ctx, params)
        }
        "strategy.build" | "executor.setup.candidates" | "setup.init" => {
            pacer_config_ops::setup_effects::setup_stays_forwarded(ctx, op, params)
        }
        _ => pacer_task_ops::job_ops::job_stays_forwarded(ctx, op, params),
    }
}
