//! Native `host list|check|setup|clean` (`src/cli.ts:791-812`).

use super::{Env, tasks};
use crate::{args::{Flag, parse_flags}, output::CmdResult};
use serde_json::json;
use std::io::IsTerminal;

const USAGE: &str = "usage: pacer host list|check|setup|clean [alias] [--repo <path>] [--json]";

pub fn host(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json"]);
    let action = parsed.pos.first().map(String::as_str).unwrap_or_default();
    let alias = parsed.pos.get(1).map(String::as_str);
    let valid = matches!(action, "list" | "check" | "setup" | "clean")
        && (action == "list" || alias.is_some())
        && parsed.pos.len() == if action == "list" { 1 } else { 2 }
        && parsed.opts.iter().all(|(key, _)| key == "json" || key == "repo")
        && parsed.opts.get("repo") != Some(&Flag::True)
        && (action == "list" || action == "clean" || !parsed.has("repo"))
        && !(action == "setup" && parsed.has("json"));
    if !valid {
        return CmdResult::fail(2, USAGE);
    }
    match action {
        "list" => tasks::call("host.list", json!({}), env),
        "clean" => tasks::call(
            "host.clean",
            json!({"alias": alias.unwrap_or_default()}),
            env,
        ),
        "check" => {
            let mut params = json!({"alias": alias.unwrap_or_default()});
            if let Some(Flag::Value(repo)) = parsed.opts.get("repo") {
                params["repo"] = json!(repo);
            }
            tasks::call("host.check", params, env)
        }
        "setup" => {
            let question = format!("Set up host {}?", alias.unwrap_or_default());
            let mut out = format!("{question} [y/N] (confirmation required)");
            if !std::io::stdin().is_terminal() {
                out.push('\n');
            }
            CmdResult::ok(out)
        }
        _ => unreachable!(),
    }
}
