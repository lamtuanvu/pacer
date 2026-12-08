use pacer_foundation::Ctx;
use serde_json::Value;

/// `repo.remove` under a holding workflow, plus `repo.list`, `repo.add`,
/// `issue.*` and `project.strategy.*` inputs that only the TypeScript
/// repository reader handles.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    (op == "repo.remove" && crate::native::repo_remove_stays_forwarded(ctx, params))
        || repo_registry_stays_forwarded(ctx, op, params)
}

/// `repo.list`, `repo.add`, `issue.*` and `project.strategy.*` inputs that only the TypeScript repository reader handles.
pub fn repo_registry_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    pacer_config_ops::repo_registry_ops::repo_list_stays_forwarded(ctx, op)
        || pacer_issues::issue_stays_forwarded(ctx, op)
        || pacer_config_ops::project_strategy_ops::project_strategy_stays_forwarded(ctx, op, params)
}
