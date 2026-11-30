//! Native `limits check|refresh` (`src/cli.ts:813-833`).

use super::{Env, tasks};
use crate::{args::parse_flags, output::CmdResult};
use pacer_cli_render::limits;
use serde_json::json;

const USAGE: &str = "usage: pacer limits check [--json] | refresh [account] [--json]";

pub fn limits(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json"]);
    let json = parsed.has("json");
    match parsed.pos.first().map(String::as_str) {
        Some("check") if parsed.pos.len() == 1 => {
            if json {
                return tasks::call_pretty("limits.check", json!({}), env, 1);
            }
            let result = tasks::call("limits.check", json!({}), env);
            if result.code != 0 {
                return result;
            }
            CmdResult::ok(limits::check_rows(&result.out))
        }
        Some("refresh") if parsed.pos.len() <= 2 => {
            let params = match parsed.pos.get(1) {
                Some(account) => json!({"account": account}),
                None => json!({}),
            };
            let client = match super::connect(env, crate::client::ConnectOpts {
                allow_fallback: false,
                ..Default::default()
            }) {
                Ok(client) => client,
                Err(error) => return CmdResult::fail(1, super::explain(&error)),
            };
            match client.call("limits.refresh", params) {
                Ok(result) if json => CmdResult::ok(pacer_cli_render::api::pretty(&result)),
                Ok(result) => CmdResult::ok(limits::refresh_rows(&result)),
                Err(error) => CmdResult::fail(1, super::explain(&error)),
            }
        }
        _ => CmdResult::fail(2, USAGE),
    }
}
