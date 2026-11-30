//! Native `setup` / `init` (`src/commands/setup.ts`).
//!
//! Argument parsing and the refusals (executor session, unknown flags,
//! unknown planner / agent) run natively with the core's exact text; the
//! machine body (agent install, service install, onboarding, dashboard)
//! falls to the core.

use super::Env;
use crate::output::CmdResult;

pub const INIT_USAGE: &str =
    "init [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]";
pub const SETUP_USAGE: &str =
    "setup [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]";

const PLANNERS: &[&str] = &["claude-code", "codex", "cursor", "opencode"];
const AGENTS: &[&str] = &["claude-code", "codex", "cursor", "opencode"];

fn executor_refusal() -> CmdResult {
    CmdResult::fail(
        2,
        "pacer: PACER_ROLE=executor: running pacer setup rewrites real agent folders; run it outside a delegated task.",
    )
}

/// `setup <arg>…` / `init <arg>…`. Returns `Some` for refusals, `None` to
/// fall through to the core for the machine body.
pub fn setup(args: &[String], env: &Env, init: bool) -> Option<CmdResult> {
    if env.get("PACER_ROLE").map(String::as_str) == Some("executor") {
        return Some(executor_refusal());
    }
    let usage = if init { INIT_USAGE } else { SETUP_USAGE };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--yes" | "--service" | "--json" | "--no-dashboard" | "--force" => i += 1,
            "--planner" | "--agents" => {
                let Some(value) = args.get(i + 1).filter(|v| !v.starts_with("--")) else {
                    return Some(CmdResult::fail(2, format!("usage: pacer {usage}")));
                };
                i += 2;
                if arg == "--planner" {
                    if !is_planner(value) {
                        return Some(CmdResult::fail(
                            2,
                            format!("unknown planner; choose {}", PLANNERS.join(", ")),
                        ));
                    }
                } else {
                    let ids: Vec<&str> = value.split(',').collect();
                    if ids.iter().any(|id| !AGENTS.contains(id)) {
                        return Some(CmdResult::fail(
                            2,
                            format!("unknown agent; choose {}", AGENTS.join(", ")),
                        ));
                    }
                }
            }
            _ => return Some(CmdResult::fail(2, format!("usage: pacer {usage}"))),
        }
    }
    // Machine body falls to the core.
    None
}

fn is_planner(v: &str) -> bool {
    let agent = v.split('@').next().unwrap_or(v);
    let has_host = v.contains('@') && v.split('@').nth(1).is_some_and(|h| !h.is_empty());
    !has_host && PLANNERS.contains(&agent)
}

pub fn setup_cmd(args: &[String], env: &Env) -> Option<CmdResult> {
    setup(args, env, false)
}

pub fn init_cmd(args: &[String], env: &Env) -> Option<CmdResult> {
    setup(args, env, true)
}
