//! Native Stop-hook entry used by the core-off CLI. Hooks fail open.
use pacer_foundation::Ctx;
use serde_json::Value;

pub fn stop(planner: &str, input: &str) -> String {
    let ctx = Ctx::from_env().at_now();
    if ctx.env.get("PACER_ROLE").is_some_and(|r| r == "executor")
        || ctx.env.contains_key("PACER_WORK_GRANT")
    {
        return String::new();
    }
    let input: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    let providers = || {
        strategy
            .as_ref()
            .and_then(|s| s["providers"].as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    };
    for cwd in std::env::current_dir()
        .ok()
        .into_iter()
        .chain(input["cwd"].as_str().map(std::path::PathBuf::from))
    {
        if pacer_lifecycle::files_search::executor_session(&ctx, &cwd, providers) {
            return String::new();
        }
    }
    if strategy
        .as_ref()
        .and_then(|s| s["planner"]["agent"].as_str())
        .is_some_and(|p| p != planner)
    {
        return String::new();
    }
    let clean = input["session_id"]
        .as_str()
        .unwrap_or("")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(96)
        .collect::<String>();
    let session = (!clean.is_empty()).then_some(clean.as_str());
    let me = match session {
        Some(s) => format!("external:{planner}:{s}"),
        None => format!("external:{planner}"),
    };
    pacer_messaging_ops::broker::hooks::stop(&ctx, &me).unwrap_or_default()
}
