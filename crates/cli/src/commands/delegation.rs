//! `pacer pause <for>` / `pacer resume` (`src/cli.ts:576-583`).

use super::{Env, connect, explain};
use crate::{
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::api::compact;
use serde_json::json;

fn run(op: &str, params: serde_json::Value, usage: &str, args: &[String], env: &Env) -> CmdResult {
    if args.len() != usize::from(op == "delegation.pause") {
        return CmdResult::fail(2, usage);
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return CmdResult::fail(2, explain(&error)),
    };
    match client.call(op, params) {
        Ok(result) => CmdResult::ok(compact(&result)),
        Err(error) => CmdResult::fail(2, explain(&error)),
    }
}

pub fn pause(args: &[String], env: &Env) -> CmdResult {
    run(
        "delegation.pause",
        json!({"for": args.first().cloned().unwrap_or_default()}),
        "usage: pacer pause <for>",
        args,
        env,
    )
}

pub fn resume(args: &[String], env: &Env) -> CmdResult {
    run(
        "delegation.resume",
        json!({}),
        "usage: pacer resume",
        args,
        env,
    )
}
