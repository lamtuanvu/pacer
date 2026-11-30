//! Native `doctor` (`src/commands/plan3.ts:88-98`, `src/install/doctor.ts`).
//!
//! Runs the collective setup checks (`doctor.run`) and renders them; exit 1 when
//! any check is `fail`.

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use pacer_cli_render::doctor::render;
use serde_json::{Value, json};

pub fn doctor(args: &[String], env: &Env) -> CmdResult {
    if !args.is_empty() && (args.len() != 1 || args[0] != "--json") {
        return CmdResult::fail(2, "usage: pacer doctor [--json]");
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(c) => c,
        Err(e) => return CmdResult::fail(2, format!("pacer: {}", e.message)),
    };
    match client.call("doctor.run", json!({})) {
        Ok(result) => {
            let checks = result.get("checks").cloned().unwrap_or(Value::Array(Vec::new()));
            let fail = checks
                .as_array()
                .map(|arr| {
                    arr.iter().any(|c| c.get("level").and_then(Value::as_str) == Some("fail"))
                })
                .unwrap_or(false);
            let out = if args.contains(&"--json".to_string()) {
                serde_json::to_string_pretty(&checks).unwrap_or_default()
            } else {
                render(&checks)
            };
            CmdResult {
                code: if fail { 1 } else { 0 },
                out,
                err: String::new(),
                keep_alive: false,
            }
        }
        Err(e) => CmdResult::fail(1, format!("pacer: {}", e.message)),
    }
}