use pacer_foundation::Ctx;
use serde_json::Value;

/// `executor.models.available` requests whose strategy only TypeScript loads, or whose models
/// only TypeScript can list. The strategy, runner and tier-target ops are native.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    op == "executor.models.available"
        && (pacer_config_ops::active_strategy_needs_core(&ctx.pacer_home)
            || pacer_config_ops::available_ops::executor_models_available_stays_forwarded(
                ctx, op, params,
            ))
}
