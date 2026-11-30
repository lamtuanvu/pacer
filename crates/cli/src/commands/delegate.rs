//! Native `pacer delegate` (`src/cli.ts:327-360`).

use super::{Env, tasks};
use crate::{
    args::{Flag, parse_flags},
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::api::compact;
use serde_json::{Value, json};
use std::path::Path;

const KINDS: &[&str] = &[
    "boilerplate", "tests", "docs", "rename", "migration", "feature", "debug", "refactor",
    "performance", "unfamiliar-code", "research",
];

fn parse_kind(value: &str) -> Result<String, String> {
    let aliases = [
        ("bugfix", "debug"), ("fix", "debug"), ("bug", "debug"), ("test", "tests"),
        ("doc", "docs"), ("perf", "performance"),
    ];
    if KINDS.contains(&value) {
        return Ok(value.to_owned());
    }
    for (alias, kind) in aliases {
        if alias == value {
            return Ok(kind.to_owned());
        }
    }
    Err(format!(
        "unknown kind \"{value}\" (allowed: {}); did you mean \"{}\"?",
        KINDS.join(", "),
        KINDS[0]
    ))
}

pub fn delegate(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(
        args,
        &["wait", "json", "force", "interactive", "acceptance-pipefail", "no-grant"],
    );
    if tasks::is_executor_session(env) {
        return CmdResult::fail(2, format!("pacer: {}", tasks::EXECUTOR_DELEGATE_ERROR));
    }
    if parsed.opts.get("brief-file") == Some(&Flag::True) {
        return CmdResult::fail(2, "pacer: --brief-file needs a path or -");
    }
    let mut brief: Value = json!({});
    if let Some(Flag::Value(file)) = parsed.opts.get("brief-file") {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        brief = serde_json::from_str(&text).unwrap_or(json!({}));
    }
    for key in [
        "title", "goal", "repo", "scope", "acceptance", "constraints", "context", "kind",
        "executor", "difficulty", "model", "worktree", "group",
    ] {
        if let Some(Flag::Value(value)) = parsed.opts.get(key) {
            brief[key] = json!(value);
        }
    }
    if let Some(Flag::Value(repo)) = parsed.opts.get("repo") {
        let absolute = Path::new(repo);
        let absolute = if absolute.is_absolute() {
            absolute.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_default()
                .join(absolute)
        };
        brief["repo"] = json!(absolute.to_string_lossy());
    }
    if let Some(kind) = brief.get("kind").and_then(Value::as_str).map(str::to_owned) {
        match parse_kind(&kind) {
            Ok(kind) => brief["kind"] = json!(kind),
            Err(error) => return CmdResult::fail(2, format!("pacer: {error}")),
        }
    }
    if parsed.has("no-grant") {
        brief["grant"] = json!(false);
    }
    if parsed.has("acceptance-pipefail") {
        brief["acceptance_pipefail"] = json!(true);
    }
    let client = match super::connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return CmdResult::fail(2, super::explain(&error)),
    };
    let result = match client.call("task.delegate", brief) {
        Ok(result) => result,
        Err(error) => return CmdResult::fail(2, super::explain(&error)),
    };
    if let Some(warnings) = result.get("warnings").and_then(Value::as_array) {
        if !warnings.is_empty() {
            return CmdResult {
                code: 0,
                out: compact(&result),
                err: compact(&json!({"code":"difficulty_missing","field":"difficulty","values":["simple","standard","complex"]})),
                ..CmdResult::default()
            };
        }
    }
    if parsed.has("wait") {
        let id = result.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
        return tasks::call("task.wait", json!({"id": id}), env);
    }
    CmdResult::ok(compact(&result))
}
