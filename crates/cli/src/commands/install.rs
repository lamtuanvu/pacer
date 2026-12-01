//! Native `install`, `uninstall`, `integrations` (`src/commands/plan3.ts`).
//!
//! Argument parsing and the executor / unknown-planner / usage refusals run
//! natively; the machine-writing bodies (`installPlanner`, `uninstallPlanner`,
//! `refreshConnectedIntegrations`) fall through to the core.

use super::Env;
use crate::output::CmdResult;

const INSTALLERS: &[&str] = &["claude-code", "codex", "cursor", "opencode"];

fn error_ok(code: i32, e: impl Into<String>) -> Option<CmdResult> {
    Some(CmdResult::fail(code, e))
}

fn bad_planner(p: Option<&str>) -> Option<CmdResult> {
    error_ok(
        2,
        format!(
            "pacer: unknown planner {}; choose {}",
            p.unwrap_or("(missing)"),
            INSTALLERS.join(", ")
        ),
    )
}

/// `isPlanner` (`src/commands/plan3.ts:27-30`): a bare runner id with no host
/// and a known installer.
fn is_planner(p: &str) -> bool {
    let Some(eq) = p.find('@') else {
        return INSTALLERS.contains(&p);
    };
    // `agent@account` is a valid install target only for known agents.
    INSTALLERS.contains(&&p[..eq])
}

fn is_executor(env: &Env) -> bool {
    env.get("PACER_ROLE").map(String::as_str) == Some("executor")
}

pub fn install(args: &[String], env: &Env) -> Option<CmdResult> {
    let planner = args.first().map(String::as_str);
    if is_executor(env) {
        return error_ok(
            2,
            "pacer: PACER_ROLE=executor: installing or uninstalling planner integrations rewrites real agent folders; run this outside a delegated task.",
        );
    }
    match planner {
        Some(p) if is_planner(p) => {}
        p => return bad_planner(p),
    }
    let flags = &args[1..];
    if flags.iter().any(|a| a != "--mcp" && a != "--no-mcp")
        || (flags.contains(&"--mcp".to_string()) && flags.contains(&"--no-mcp".to_string()))
    {
        return error_ok(2, "usage: pacer install <planner> [--mcp|--no-mcp]");
    }
    // Body: write the agent integration. Falls to the core.
    None
}

pub fn uninstall(args: &[String], env: &Env) -> Option<CmdResult> {
    let planner = args.first().map(String::as_str);
    if is_executor(env) {
        return error_ok(
            2,
            "pacer: PACER_ROLE=executor: installing or uninstalling planner integrations rewrites real agent folders; run this outside a delegated task.",
        );
    }
    match planner {
        Some(p) if is_planner(p) => {}
        p => return bad_planner(p),
    }
    if args.len() != 1 {
        return error_ok(2, "usage: pacer uninstall <planner>");
    }
    // Body: undo the integration. Falls to the core.
    None
}

pub fn integrations(args: &[String], _env: &Env) -> Option<CmdResult> {
    if args.first().map(String::as_str) != Some("refresh")
        || args.len() > 2
        || args.iter().skip(1).any(|a| a != "--json")
    {
        return error_ok(2, "usage: pacer integrations refresh [--json]");
    }
    None
}