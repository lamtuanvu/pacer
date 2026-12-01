//! Native `orca` (`src/commands/plan2b.ts`). `orca status` reads the Orca
//! runtime (bound run + live pacer workers); argument validation runs natively
//! and the runtime read falls to the core.

use super::Env;
use crate::output::CmdResult;

const USAGE: &str = "usage: pacer orca status [--json]";

pub fn orca(args: &[String], _env: &Env) -> Option<CmdResult> {
    if args.first().map(String::as_str) != Some("status") {
        return Some(CmdResult::fail(2, USAGE.to_string()));
    }
    if args.iter().skip(1).any(|a| a != "--json") {
        return Some(CmdResult::fail(2, USAGE.to_string()));
    }
    None
}