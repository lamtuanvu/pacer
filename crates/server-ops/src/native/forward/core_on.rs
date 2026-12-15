use pacer_foundation::Ctx;
use serde_json::Value;

/// The core-on exceptions X4 to X7 (see [`pacer_task_ops::core_on`]) and the Claude usage probe.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    pacer_task_ops::core_on::stays_forwarded(ctx, op, params)
        || (op == "account.usage.check"
            && !pacer_foundation::core_off::is_off()
            && pacer_account_ops::usage_check_plan(ctx, params).is_ok_and(|plan| plan.probe))
}
