//! Native `machine` (`src/commands/machine.ts:17-39`).

use super::{Env, caller_refusal, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use pacer_cli_render::{api::pretty_indent, machine::format};
use serde_json::json;

const USAGE: &str = "usage: pacer machine show | rename <name> | rotate --yes [--json]";

pub fn machine(args: &[String], env: &Env) -> CmdResult {
    let json = args.iter().any(|arg| arg == "--json");
    let yes = args.iter().any(|arg| arg == "--yes");
    let rest: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "--json" && arg.as_str() != "--yes")
        .cloned()
        .collect();
    let verb = rest.first().map(String::as_str).unwrap_or("show");
    let tail = &rest[rest.len().min(1)..];
    if !matches!(verb, "show" | "rename" | "rotate")
        || (verb == "rename" && tail.is_empty())
        || (verb != "rename" && !tail.is_empty())
        || (yes && verb != "rotate")
    {
        return CmdResult::fail(2, format!("pacer: {USAGE}"));
    }
    let op = match verb {
        "rotate" => "machine.rotate",
        "rename" => "machine.set",
        _ => "machine.get",
    };
    if verb != "show" {
        if let Some(refusal) = caller_refusal(env, op) {
            return CmdResult::fail(2, format!("pacer: {refusal}"));
        }
    }
    if verb == "rotate" && !yes {
        return CmdResult::fail(
            2,
            "pacer: rotating the machine key replaces this machine's id; paired machines that cannot be told must pair again. Re-run with --yes.",
        );
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return super::explain_error(&error),
    };
    let result = if verb == "rotate" {
        client.call("machine.rotate", json!({}))
    } else if verb == "show" {
        client.call("machine.get", json!({}))
    } else {
        let current = match client.call("machine.get", json!({})) {
            Ok(current) => current,
            Err(error) => return super::explain_error(&error),
        };
        let rev = current
            .get("rev")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        client.call(
            "machine.set",
            json!({"name": tail.join(" "), "expect_rev": rev}),
        )
    };
    match result {
        Ok(result) => {
            if json {
                CmdResult::ok(pretty_indent(&result, 2))
            } else {
                CmdResult::ok(format(&result))
            }
        }
        Err(error) => super::explain_error(&error),
    }
}
