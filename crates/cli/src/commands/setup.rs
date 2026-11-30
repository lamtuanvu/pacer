//! Native `setup` / `init` (`src/commands/setup.ts`).
//!
//! The setup flow finishes by running the TTY dashboard; argument validation
//! (`init <planner>`) runs natively and the machine body falls to the core.

use super::Env;
use crate::output::CmdResult;

const INIT_USAGE: &str = "usage: pacer init <claude-code|codex|cursor|opencode>  set up strategy, service, agents and Orca live panel";

pub fn setup(args: &[String], _env: &Env) -> Option<CmdResult> {
    if args.is_empty() {
        // `setup` with no planner delegates to `init` with the default flow.
        return None;
    }
    if args == ["--help"] || args == ["-h"] {
        return Some(CmdResult::fail(2, INIT_USAGE.to_string()));
    }
    let planner = args.first().map(String::as_str);
    match planner {
        Some(p) if matches!(p, "claude-code" | "codex" | "cursor" | "opencode") => None,
        Some(p) => Some(CmdResult::fail(
            2,
            format!("pacer: unknown planner {p}; choose claude-code, codex, cursor, opencode"),
        )),
        None => {
            if args.len() > 1 {
                Some(CmdResult::fail(2, INIT_USAGE.to_string()))
            } else {
                None
            }
        }
    }
}

pub fn init(args: &[String], env: &Env) -> Option<CmdResult> {
    setup(args, env)
}