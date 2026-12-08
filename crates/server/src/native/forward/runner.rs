use pacer_foundation::Ctx;
use serde_json::Value;

/// `runner.add`, `runner.check`, `attention.*` and `snapshot.get` inputs whose
/// effects or items only the TypeScript core owns.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    pacer_config_ops::runner_ops::runner_stays_forwarded(ctx, op, params)
        || pacer_config_ops::runner_check_ops::runner_check_stays_forwarded(ctx, op, params)
        || pacer_task_ops::attention_ops::attention_stays_forwarded(ctx, op, params)
        || pacer_task_ops::snapshot_get_ops::snapshot_get_stays_forwarded(ctx, op)
}
