//! Native `update` (`src/commands/plan5.ts`).
//!
//! `update --check [--json]` runs the `update.check` op natively; the actual
//! self-upgrade (replace binary, refresh integrations, restart service) falls to
//! the core. The executor refusal and arg validation are ported locally.

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use serde_json::json;

const UPGRADE_CLI_REFUSAL: &str = "work-grant upgrade refusal";

pub fn update(args: &[String], env: &Env) -> Option<CmdResult> {
    let o = parse_update_args(args);
    if let Err(msg) = &o {
        return Some(CmdResult::fail(2, msg.clone()));
    }
    let o = o.unwrap();
    if !o.check && env.get("PACER_ROLE").map(String::as_str) == Some("executor") {
        return Some(CmdResult::fail(
            2,
            format!("pacer update: {UPGRADE_CLI_REFUSAL}"),
        ));
    }
    if o.check && o.to.is_none() {
        let client = match connect(env, ConnectOpts::default()) {
            Ok(c) => c,
            Err(e) => return Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
        };
        return match client.call("update.check", json!({ "force": o.force })) {
            Ok(result) => {
                let out = if o.json {
                    serde_json::to_string_pretty(&result).unwrap_or_default()
                } else {
                    let current = result.get("current").and_then(|v| v.as_str()).unwrap_or("");
                    let latest = result.get("latest").and_then(|v| v.as_str()).unwrap_or("");
                    let available = result.get("available").and_then(|v| v.as_bool()).unwrap_or(false);
                    if available {
                        format!("update available: {current} → {latest}\n  Run pacer update to install it.")
                    } else {
                        format!("pacer is up to date ({current})")
                    }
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
    // Self-upgrade body: falls to the core.
    None
}

struct UpdateArgs {
    check: bool,
    json: bool,
    to: Option<String>,
    force: bool,
}

fn parse_update_args(args: &[String]) -> Result<UpdateArgs, String> {
    let mut o = UpdateArgs { check: false, json: false, to: None, force: false };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => {
                o.check = true;
                i += 1;
            }
            "--json" => {
                o.json = true;
                i += 1;
            }
            "--to" => {
                let v = args.get(i + 1).cloned();
                match v {
                    Some(v) if !v.starts_with("--") => {
                        o.to = Some(v);
                        i += 2;
                    }
                    _ => return Err("--to requires a value".to_string()),
                }
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(o)
}