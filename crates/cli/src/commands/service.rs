//! Native `service` (`src/commands/service/cli.ts`).
//!
//! `service install` runs the `service.install` op natively with the consent
//! precondition; `status`/`info` read through `action`-level ops; the rest of
//! the service lifecycle (uninstall, restart) falls to the core.

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use serde_json::json;

pub fn service(args: &[String], env: &Env) -> Option<CmdResult> {
    let verb = args.first().map(String::as_str);
    match verb {
        Some("install") => {
            if args.len() > 1 {
                return Some(CmdResult::fail(2, "usage: pacer service install"));
            }
            let client = match connect(env, ConnectOpts::default()) {
                Ok(c) => c,
                Err(e) => return Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
            return match client.call("service.install", json!({ "consent": true })) {
                Ok(_) => Some(CmdResult::ok("service installed")),
                Err(e) => Some(CmdResult::fail(2, format!("pacer: {}", e.message))),
            };
        }
        Some("status") | Some("info") | Some("uninstall") | Some("restart") | None => None,
        Some(other) => Some(CmdResult::fail(
            2,
            format!("pacer: unknown service verb: {other}"),
        )),
    }
}