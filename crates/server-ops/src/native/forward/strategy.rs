use pacer_foundation::Ctx;
use serde_json::Value;

/// `executor.models.available` requests whose strategy only TypeScript loads, or whose models
/// only TypeScript can list. The strategy, runner and tier-target ops are native.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    (op == "executor.models.available"
        && (pacer_config_ops::active_strategy_needs_core(&ctx.pacer_home)
            || pacer_config_ops::available_ops::executor_models_available_stays_forwarded(
                ctx, op, params,
            )))
        || planner_install_stays_forwarded(op, params)
}

/// `config.set planner` without `integrations: "skip"` installs the planner's agent
/// integrations, which only the TypeScript core can do (the Rust installer is S2). With the core
/// on it stays forwarded; with the core off the native answer is `unavailable` (the op is in
/// `CORE_OFF_NATIVE`).
fn planner_install_stays_forwarded(op: &str, params: &Value) -> bool {
    op == "config.set"
        && params["key"] == "planner"
        && params["integrations"].as_str() != Some("skip")
}

#[cfg(test)]
mod tests {
    use super::planner_install_stays_forwarded as forwarded;
    use serde_json::json;

    #[test]
    fn only_a_planner_change_that_installs_stays_forwarded() {
        assert!(forwarded(
            "config.set",
            &json!({"key": "planner", "value": "codex"})
        ));
        assert!(forwarded(
            "config.set",
            &json!({"key": "planner", "integrations": "install"})
        ));
        assert!(!forwarded(
            "config.set",
            &json!({"key": "planner", "integrations": "skip"})
        ));
        assert!(!forwarded("config.set", &json!({"key": "update_check"})));
        assert!(!forwarded("config.get", &json!({"key": "planner"})));
    }
}
