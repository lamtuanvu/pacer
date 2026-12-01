//! Native `account` and `runner` (`src/commands/accounts.ts`, `src/commands/
//! plan4.ts`). Reads and removes run op-backed; the interactive wizards (add,
//! signin, edit, adopt, block, reorder) fall to the core.

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use pacer_cli_render::accounts;
use serde_json::{Value, json};

pub fn account(args: &[String], env: &Env) -> Option<CmdResult> {
    let verb = args.first().map(String::as_str);
    let rest = &args[1..];
    match verb {
        Some("list") => {
            if rest.iter().any(|a| a != "--json") {
                return Some(CmdResult::fail(2, "usage: pacer account list [--json]"));
            }
            let client = match connect(env, ConnectOpts::default()) {
                Ok(c) => c,
                Err(e) => return Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
            return match client.call("account.list", json!({})) {
                Ok(rows) => {
                    let out = if rest.contains(&"--json".to_string()) {
                        serde_json::to_string_pretty(&rows).unwrap_or_default()
                    } else {
                        accounts::render_accounts(&rows)
                    };
                    Some(CmdResult {
                        code: 0,
                        out,
                        err: String::new(),
                        keep_alive: false,
                    })
                }
                Err(e) => Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
        }
        Some("remove") => {
            let name = rest.first().map(String::as_str);
            let Some(name) = name else {
                return Some(CmdResult::fail(2, "usage: pacer account remove <name>"));
            };
            let client = match connect(env, ConnectOpts::default()) {
                Ok(c) => c,
                Err(e) => return Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
            return match client.call("account.remove", json!({ "name": name })) {
                Ok(result) => {
                    let removed = result.get("removed").and_then(Value::as_bool).unwrap_or(false);
                    let out = if removed {
                        format!("removed {name}")
                    } else {
                        String::new()
                    };
                    Some(CmdResult {
                        code: if removed { 0 } else { 2 },
                        out,
                        err: String::new(),
                        keep_alive: false,
                    })
                }
                Err(e) => Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
        }
        Some(_) | None => None, // wizards fall to the core
    }
}

pub fn runner(args: &[String], env: &Env) -> Option<CmdResult> {
    let verb = args.first().map(String::as_str);
    let rest = &args[1..];
    match verb {
        Some("list") => {
            if rest.iter().any(|a| a != "--json") {
                return Some(CmdResult::fail(2, "usage: pacer runner list [--json]"));
            }
            let client = match connect(env, ConnectOpts::default()) {
                Ok(c) => c,
                Err(e) => return Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
            return match client.call("runner.list", json!({})) {
                Ok(rows) => {
                    let out = if rest.contains(&"--json".to_string()) {
                        serde_json::to_string_pretty(&rows).unwrap_or_default()
                    } else {
                        accounts::render_runners(&rows)
                    };
                    Some(CmdResult {
                        code: 0,
                        out,
                        err: String::new(),
                        keep_alive: false,
                    })
                }
                Err(e) => Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
        }
        Some(_) | None => None, // set/block/reorder/etc. fall to the core
    }
}