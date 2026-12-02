//! Native `report` and `_session-hook` (`src/cli.ts:932-942`). Both run only
//! when `PACER_RUN_DIR` and `PACER_REPORT_TOKEN` are present in the connection
//! environment; the router falls through to core otherwise.

use super::{Env, ctx};
use crate::output::CmdResult;
use pacer_sessions::reports::{agent_hook, report_command, report_destination};
use serde_json::Value;
use std::path::PathBuf;

fn run_dir(env: &Env) -> Option<PathBuf> {
    env.get("PACER_RUN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn enabled(env: &Env) -> bool {
    run_dir(env).is_some()
        && env
            .get("PACER_REPORT_TOKEN")
            .is_some_and(|t| !t.is_empty())
}

/// `pacer report` — a local session's report, replayed from its task file.
pub fn report(args: &[String], env: &Env) -> CmdResult {
    if !enabled(env) {
        return CmdResult::fail(2, "pacer: report needs PACER_RUN_DIR and PACER_REPORT_TOKEN");
    }
    let (code, out, err) = report_command(args, &ctx(env));
    CmdResult {
        code,
        out,
        err,
        keep_alive: false,
    }
}

/// `pacer _session-hook <run-dir>` (`src/cli.ts:933-940`).
pub fn session_hook(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    if args.len() != 1 {
        return CmdResult::fail(2, "usage: pacer _session-hook <run-dir>");
    }
    if !enabled(env) {
        return CmdResult::fail(2, "pacer: _session-hook needs PACER_RUN_DIR and PACER_REPORT_TOKEN");
    }
    let c = ctx(env);
    let destination = match report_destination(&c, None, false) {
        Ok(d) => d,
        Err(e) => return CmdResult::fail(2, format!("pacer: {e}")),
    };
    if destination.source != "agent" {
        return CmdResult::fail(2, "pacer: invalid hook destination");
    }
    let supplied = match std::fs::canonicalize(&args[0]) {
        Ok(p) => p,
        Err(e) => return CmdResult::fail(2, format!("pacer: {e}")),
    };
    if supplied != destination.dir {
        return CmdResult::fail(2, "pacer: invalid hook destination");
    }
    let Ok(input) = serde_json::from_str::<Value>(stdin) else {
        return CmdResult::ok(String::new());
    };
    agent_hook(&destination.dir, &input, c.now);
    CmdResult::ok(String::new())
}
