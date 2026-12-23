//! `pacer install|uninstall <planner>` and `pacer integrations refresh [--json]`: connect and
//! disconnect the agent CLIs and refresh what was connected (`src/commands/plan3.ts`).
//! `uninstall --all` is the installation owner's (`pacer_install::cli`). `pacer init|setup` use
//! the same connect step (`pacer_planners::manage::install_planner`) in S4.8.
use crate::{caller_policy::executor_session_by_role, env::CliEnv};
use pacer_agent_connect::render::pretty;
use pacer_foundation::Ctx;
use pacer_planners::{
    manage::{
        PLANNERS, Selection, install_planner, render_install, render_uninstall, uninstall_planner,
    },
    reconcile::{reconcile_integrations, refuse_integrations},
};
use std::collections::HashMap;

const INSTALL_USAGE: &str = "usage: pacer install <planner> [--mcp|--no-mcp]";
const UNINSTALL_USAGE: &str = "usage: pacer uninstall <planner>";
const REFRESH_USAGE: &str = "usage: pacer integrations refresh [--json]";

/// What a command prints and how it ends.
pub struct Done {
    pub code: i32,
    pub out: String,
    pub err: String,
}

fn done(code: i32, out: impl Into<String>, err: impl Into<String>) -> Done {
    Done {
        code,
        out: out.into(),
        err: err.into(),
    }
}

fn refusal(what: &str) -> Done {
    done(
        2,
        "",
        format!(
            "pacer: PACER_ROLE=executor: {what} rewrites real agent folders; run this outside a delegated task."
        ),
    )
}

fn bad_planner(planner: Option<&str>) -> Done {
    done(
        2,
        "",
        format!(
            "pacer: unknown planner {}; choose {}",
            planner.unwrap_or("(missing)"),
            PLANNERS.join(", ")
        ),
    )
}

/// An executor session: the role, or a working directory in a task worktree. A directory that
/// cannot be read is treated as one: these verbs rewrite real agent folders.
fn executor(env: &CliEnv) -> bool {
    match std::env::current_dir() {
        Ok(cwd) => executor_session_by_role(env, &cwd),
        Err(_) => env.role.as_deref() != Some("orchestrator"),
    }
}

fn ctx(env: &CliEnv) -> Ctx {
    Ctx::with(
        env.home.clone(),
        env.pacer_home.clone(),
        env.vars.clone(),
        pacer_foundation::ctx::unix_now(),
    )
}

pub fn install(args: &[String], env: &CliEnv) -> Done {
    let planner = args.first().map(String::as_str);
    if executor(env) {
        return refusal("installing or uninstalling planner integrations");
    }
    let Some(selection) = planner.and_then(Selection::parse) else {
        return bad_planner(planner);
    };
    let flags = &args[1..];
    let (mcp, no_mcp) = (
        flags.iter().any(|a| a == "--mcp"),
        flags.iter().any(|a| a == "--no-mcp"),
    );
    if flags.iter().any(|a| a != "--mcp" && a != "--no-mcp") || (mcp && no_mcp) {
        return done(2, "", INSTALL_USAGE);
    }
    let mcp = if mcp {
        Some(true)
    } else if no_mcp {
        Some(false)
    } else {
        None
    };
    let ctx = ctx(env);
    let registry = match pacer_planner_host::cli::registry(&ctx) {
        Ok(registry) => registry,
        Err(e) => return done(1, "", format!("pacer: {}", e.message)),
    };
    match install_planner(&ctx, &registry, &selection, mcp) {
        Ok(outcome) => done(0, render_install(&outcome), ""),
        Err(e) => done(1, "", format!("pacer: {}", e.message)),
    }
}

pub fn uninstall(args: &[String], env: &CliEnv) -> Done {
    let planner = args.first().map(String::as_str);
    if executor(env) {
        return refusal("installing or uninstalling planner integrations");
    }
    let Some(selection) = planner.and_then(Selection::parse) else {
        return bad_planner(planner);
    };
    if args.len() != 1 {
        return done(2, "", UNINSTALL_USAGE);
    }
    let ctx = ctx(env);
    let registry = match pacer_planner_host::cli::registry(&ctx) {
        Ok(registry) => registry,
        Err(e) => return done(1, "", format!("pacer: {}", e.message)),
    };
    match uninstall_planner(&ctx, &registry, &selection) {
        Ok(Some(report)) => done(0, render_uninstall(&report), ""),
        Ok(None) => done(
            1,
            "",
            format!("pacer: {} is not installed", planner.unwrap_or_default()),
        ),
        Err(e) => done(1, "", format!("pacer: {}", e.message)),
    }
}

pub fn refresh(args: &[String], env: &CliEnv) -> Done {
    let json = args.iter().skip(1).any(|a| a == "--json");
    if args.first().map(String::as_str) != Some("refresh")
        || args.iter().skip(1).any(|a| a != "--json")
        || args.len() > 2
    {
        return done(2, "", REFRESH_USAGE);
    }
    if executor(env) {
        return refusal("refreshing planner integrations");
    }
    let ctx = ctx(env);
    // Without a planner to ask, every record is a conflict with the reason, as in TypeScript.
    let rows = match pacer_planner_host::cli::registry(&ctx) {
        Ok(registry) => reconcile_integrations(&ctx, &registry, None),
        Err(e) => refuse_integrations(&ctx, &e),
    };
    match rows {
        Ok(rows) => {
            let code = i32::from(rows.iter().any(|r| r.is_unresolved()));
            let out = if json {
                pretty(&serde_json::Value::Array(
                    rows.iter().map(|r| r.to_json()).collect(),
                ))
            } else {
                rows.iter()
                    .map(|r| {
                        format!(
                            "{}: {}{}{}",
                            r.target,
                            r.state,
                            r.detail
                                .as_ref()
                                .map_or(String::new(), |d| format!(": {d}")),
                            r.hint.as_ref().map_or(String::new(), |h| format!(". {h}")),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            done(code, out, "")
        }
        Err(_) => done(
            1,
            "",
            "pacer: integration refresh failed; run pacer doctor for recovery guidance",
        ),
    }
}

/// The verbs of this module; `None` for any other.
pub fn run(args: &[String], vars: &HashMap<String, String>) -> Option<i32> {
    let verb = args.first()?.as_str();
    if !matches!(verb, "install" | "uninstall" | "integrations") {
        return None;
    }
    let env = CliEnv::from_vars(vars.clone());
    let rest = &args[1..];
    let result = match verb {
        "install" => install(rest, &env),
        "uninstall" => uninstall(rest, &env),
        _ => refresh(rest, &env),
    };
    let write = |text: &str, err: bool| {
        if text.is_empty() {
            return;
        }
        let text = if text.ends_with('\n') {
            text.to_string()
        } else {
            format!("{text}\n")
        };
        if err {
            eprint!("{text}");
        } else {
            print!("{text}");
        }
    };
    write(&result.out, false);
    write(&result.err, true);
    Some(result.code)
}
