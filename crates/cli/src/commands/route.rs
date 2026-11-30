//! Native `route` and `route --explain` (`src/cli.ts:251-297`).

use super::{Env, tasks};
use crate::{
    args::{Flag, parse_flags},
    output::CmdResult,
};
use serde_json::json;

pub fn route(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "explain"]);
    if parsed.has("explain") {
        let goal = parsed
            .pos
            .first()
            .map(String::as_str)
            .or_else(|| match parsed.opts.get("goal") {
                Some(Flag::Value(value)) => Some(value.as_str()),
                _ => None,
            });
        if goal.map_or(true, |text| text.trim().is_empty()) {
            return CmdResult::fail(2, "pacer: --explain needs --goal <text> or --goal-file <path>");
        }
        let params = json!({"goal": goal.unwrap_or_default()});
        return if parsed.has("json") {
            tasks::call_pretty("dispatch.explain", params, env, 1)
        } else {
            tasks::call("dispatch.explain", params, env)
        };
    }
    if parsed.opts.get("repo") == Some(&Flag::True) {
        return CmdResult::fail(2, "pacer: --repo requires a path or repository key");
    }
    let json = parsed.has("json");
    let kind = parsed.pos.first().cloned();
    let mut params = json!({});
    if let Some(kind) = kind {
        params["kind"] = json!(kind);
    }
    if let Some(Flag::Value(repo)) = parsed.opts.get("repo") {
        params["repo"] = json!(repo);
    }
    if json {
        return tasks::call_pretty("routing.route", params, env, 1);
    }
    tasks::call("routing.route", params, env)
}
