use pacer_foundation::Ctx;
use serde_json::Value;

/// A workflow review may hold a task these operations dismiss, archive or clean:
/// only Core knows which, so it takes them when a workflow could be involved. While the core
/// runs, the definition operations are native for the person and a caller carrying a grant, a
/// role or an executor directory stays with Core; with the core off nothing here forwards.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    pacer_workflow::workflow_defs_stay_forwarded(ctx, op)
        || pacer_workflow_run::run_ops_stay_forwarded(op)
        || crate::native::workflow_hold_stays_forwarded(ctx, op, params)
        || crate::native::task_clean::task_clean_stays_forwarded(ctx, op)
}
