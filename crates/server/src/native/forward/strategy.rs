use pacer_foundation::Ctx;
use serde_json::Value;

/// `runner.models.*`, `dispatch.tierTargets.*` and `executor.models.available`
/// requests whose strategy only TypeScript loads, or whose runners only
/// TypeScript can list.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    matches!(
        op,
        "runner.models.get"
            | "runner.models.set"
            | "runner.models.set_many"
            | "dispatch.tierTargets.get"
            | "dispatch.tierTargets.set"
            | "executor.models.available"
    ) && (pacer_config_ops::active_strategy_needs_core(&ctx.pacer_home)
        || pacer_config_ops::runner_models_ops::runner_models_stays_forwarded(ctx, op, params)
        || pacer_config_ops::available_ops::executor_models_available_stays_forwarded(
            ctx, op, params,
        ))
}
