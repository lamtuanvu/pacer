//! Native `project strategy` (`src/commands/project-strategy.ts:13-41`).

use super::{Env, connect};
use crate::{
    args::{Flag, command_args},
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::{
    api::pretty_indent,
    project::{format, format_list},
};
use serde_json::{Value, json};

const USAGE: &str = "usage: pacer project strategy list | show --repo <path-or-key> | set --repo <path-or-key> --executors <id,id> | remove --repo <path-or-key> [--json]";

fn fail(message: impl AsRef<str>) -> CmdResult {
    CmdResult::fail(2, format!("pacer: {}", message.as_ref()))
}

pub fn project(args: &[String], env: &Env) -> CmdResult {
    let section = args.first().map(String::as_str).unwrap_or_default();
    let verb = args.get(1).map(String::as_str).unwrap_or_default();
    if section != "strategy" || !matches!(verb, "list" | "show" | "set" | "remove") {
        return fail(USAGE);
    }
    let rest = &args[2..];
    // The empty-list guidance runs before commandArgs, exactly as in TS.
    if verb == "set" {
        if let Some(index) = rest.iter().position(|arg| arg == "--executors") {
            if let Some(value) = rest.get(index + 1) {
                if !value.starts_with("--") && !value.split(',').any(|id| !id.trim().is_empty()) {
                    let repo = rest
                        .iter()
                        .position(|arg| arg == "--repo")
                        .and_then(|index| rest.get(index + 1))
                        .filter(|repo| !repo.starts_with("--"))
                        .map(|repo| serde_json::to_string(repo).unwrap_or_default())
                        .unwrap_or_else(|| "\"<path-or-key>\"".into());
                    return fail(format!(
                        "--executors needs at least one executor id. To use the global strategy for this repository, run: pacer project strategy remove --repo {repo}"
                    ));
                }
            }
        }
    }
    let parsed = match command_args(rest, &["repo", "executors"], &["json"]) {
        Ok(parsed) => parsed,
        Err(message) => return fail(message),
    };
    let flags = &parsed.opts;
    let json = flags.contains("json");
    let repo = match flags.get("repo") {
        Some(Flag::Value(repo)) => Some(repo.as_str()),
        _ => None,
    };
    if !parsed.pos.is_empty()
        || (verb != "list" && repo.is_none())
        || (verb == "set" && !matches!(flags.get("executors"), Some(Flag::Value(_))))
    {
        return fail(USAGE);
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return super::explain_error(&error),
    };
    let result = if verb == "list" {
        client.call("project.strategy.list", json!({}))
    } else {
        let current = match client.call("project.strategy.get", json!({"repo": repo})) {
            Ok(current) => current,
            Err(error) => return super::explain_error(&error),
        };
        if verb == "show" {
            Ok(current)
        } else {
            let revision = current.get("rev").cloned().unwrap_or(Value::Null);
            let mut params = serde_json::Map::new();
            params.insert("repo".into(), json!(repo));
            params.insert("expect_rev".into(), revision);
            if verb == "set" {
                let executors = match flags.get("executors") {
                    Some(Flag::Value(value)) => value
                        .split(',')
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                };
                params.insert("executors".into(), json!(executors));
            }
            client.call(&format!("project.strategy.{verb}"), Value::Object(params))
        }
    };
    match result {
        Ok(result) => {
            if json {
                CmdResult::ok(pretty_indent(&result, 2))
            } else if let Some(views) = result.as_array() {
                CmdResult::ok(format_list(views))
            } else {
                CmdResult::ok(format(&result))
            }
        }
        Err(error) => super::explain_error(&error),
    }
}
