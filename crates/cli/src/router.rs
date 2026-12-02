//! clap is the router only: one subcommand per name, each with a raw argv.
//! No clap-generated help or error text is ever shown; the core's text is.

use super::{
    commands::{self, Env},
    output::{CmdResult, emit},
};
use crate::core_exec::resolve_core;
use pacer_cli_render::usage;
use std::{path::Path, sync::LazyLock};

/// Read hook/grant stdin with a short deadline so an open pipe never keeps the
/// front-door alive for the producer to close it.
fn read_raw_stdin() -> String {
    use std::io::Read;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut input = Vec::new();
        let result = std::io::stdin()
            .read_to_end(&mut input)
            .map(|_| String::from_utf8_lossy(&input).into_owned());
        let _ = send.send(result);
    });
    receive
        .recv_timeout(std::time::Duration::from_millis(1500))
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

/// Every top-level command name from `src/commands/index.ts` and `src/cli.ts`.
/// clap only classifies; `--`-prefixed names are matched before it in `run`.
pub const NAMES: &[&str] = &[
    "dashboard",
    "status",
    "pause",
    "resume",
    "route",
    "project",
    "delegate",
    "wait",
    "review",
    "task",
    "tasks",
    "executor",
    "report",
    "takeover",
    "attach",
    "stop",
    "answer",
    "send",
    "retry",
    "clean",
    "host",
    "limits",
    "mcp",
    "api",
    "serve",
    "use",
    "account",
    "runner",
    "config",
    "setup",
    "init",
    "help",
    "dispatch",
    "attachment",
    "orca",
    "integrations",
    "install",
    "uninstall",
    "doctor",
    "guard",
    "statusline",
    "session-start",
    "_activity",
    "bench",
    "version",
    "update",
    "strategy",
    "service",
    "open",
    "desktop-update",
    "plugin",
    "session",
    "machine",
    "discovery",
    "msg",
    "tree",
    "watch",
    "ask",
    "report-limit",
    "dashboard-update",
    "_task-history",
    "_session",
    "_session-hook",
    "_run",
    "step",
    "run",
    "question",
    "self-repair",
    "plugin-sdk",
    "completion",
];

static ROUTER: LazyLock<clap::Command> = LazyLock::new(|| {
    let mut command = clap::Command::new("pacer")
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .disable_version_flag(true)
        .allow_external_subcommands(true)
        .arg(
            clap::Arg::new("args")
                .trailing_var_arg(true)
                .allow_hyphen_values(true)
                .num_args(0..),
        );
    for name in NAMES {
        command = command.subcommand(
            clap::Command::new(*name).arg(
                clap::Arg::new("raw")
                    .trailing_var_arg(true)
                    .allow_hyphen_values(true)
                    .num_args(0..),
            ),
        );
    }
    command
});

fn is_known(name: &str) -> bool {
    ROUTER.find_subcommand(name).is_some()
}

fn version() -> String {
    option_env!("PACER_BUILD_VERSION")
        .unwrap_or(env!("CARGO_PKG_VERSION"))
        .to_owned()
}

/// `isUserPlannerHook` (`src/cli.ts:486-490`). `rest` is argv after the command.
fn is_user_planner_hook(cmd: &str, rest: &[String]) -> bool {
    match (cmd, rest) {
        ("statusline", []) => true,
        ("status", [flag, planner]) => {
            flag == "--hook"
                && matches!(
                    planner.as_str(),
                    "claude-code" | "codex" | "cursor" | "opencode"
                )
        }
        ("msg", [hook, kind, flag, planner]) => {
            hook == "hook"
                && matches!(kind.as_str(), "session" | "stop" | "prompt")
                && flag == "--planner"
                && matches!(planner.as_str(), "claude-code" | "codex")
        }
        _ => false,
    }
}

/// The core's grant preamble (`src/cli.ts:525-533`). `args` is the full argv
/// including the command name (same shape `dispatch` passes to `run`).
fn grant_refusal(cmd: &str, args: &[String], env: &Env) -> Option<i32> {
    let rest = args.get(1..).unwrap_or(&[]);
    // Under a work/run grant, planner status/statusline/msg hooks are silent no-ops.
    if (env.contains_key("PACER_WORK_GRANT")
        || env.contains_key("PACER_RUN_GRANT")
        || env.get("PACER_ROLE").map(String::as_str) == Some("orchestrator"))
        && !env.contains_key("PACER_ASSISTANT_GRANT")
        && is_user_planner_hook(cmd, rest)
    {
        return Some(emit(&CmdResult::ok(String::new())));
    }
    let strict_guard = cmd == "guard"
        && rest.first().map(String::as_str) == Some("--planner")
        && env.get("PACER_ENFORCEMENT_MODE").map(String::as_str) == Some("strict");
    if env.contains_key("PACER_WORK_GRANT")
        && !strict_guard
        && !matches!(cmd, "dispatch" | "mcp" | "api" | "review")
    {
        // Non-hook `status` is refused earlier in `dispatch.rs` with the
        // shipped "cannot read global status" text; other commands share this.
        if cmd == "status" {
            return None;
        }
        return Some(emit(&CmdResult::fail(
            2,
            "pacer: work grants only allow scoped dispatch commands",
        )));
    }
    if env.contains_key("PACER_ASSISTANT_GRANT") && cmd != "mcp" {
        return Some(emit(&CmdResult::fail(
            2,
            "pacer: an assistant grant only allows the MCP server",
        )));
    }
    None
}

/// Returns `Some(exit code)` when the command is native here; `None` means
/// fall through to `exec_core` so each PR shrinks independently.
pub fn run(args: &[String], env: &Env) -> Option<i32> {
    let cmd = args.first().map(String::as_str).unwrap_or("status");
    if let Some(code) = grant_refusal(cmd, args, env) {
        return Some(code);
    }
    match cmd {
        "help" | "--help" | "-h" => return Some(emit(&CmdResult::ok(usage::help()))),
        "--pacer-component-descriptor" if args.len() > 1 => {
            return Some(emit(&CmdResult::fail(
                2,
                "usage: pacer --pacer-component-descriptor",
            )));
        }
        "version" | "--version" if args.len() > 1 => {
            return Some(emit(&CmdResult::ok(format!("pacer {}", version()))));
        }
        "pause" => return Some(emit(&commands::delegation::pause(&args[1..], env))),
        "resume" => return Some(emit(&commands::delegation::resume(&args[1..], env))),
        "tasks" => return Some(emit(&commands::tasks::tasks(&args[1..], env))),
        "task" => return Some(emit(&commands::tasks::request_review(&args[1..], env))),
        "wait" | "review" | "dismiss" | "retry" | "stop" => {
            return Some(emit(&commands::tasks::verdicts(cmd, &args[1..], env)));
        }
        "answer" => return Some(emit(&commands::tasks::answer(&args[1..], env))),
        "send" => return Some(emit(&commands::tasks::send(&args[1..], env))),
        "clean" => return Some(emit(&commands::tasks::clean(&args[1..], env))),
        "report-limit" => return Some(emit(&commands::tasks::report_limit(&args[1..], env))),
        "use" => return Some(emit(&commands::tasks::use_strategy(&args[1..], env))),
        "delegate" => return Some(emit(&commands::delegate::delegate(&args[1..], env))),
        "route" => return Some(emit(&commands::route::route(&args[1..], env))),
        "limits" => return Some(emit(&commands::limits::limits(&args[1..], env))),
        "host" => return Some(emit(&commands::hosts::host(&args[1..], env))),
        "executor" => return Some(emit(&commands::executor::executor(&args[1..], env))),
        "dispatch" => return Some(emit(&commands::dispatch::dispatch(&args[1..], env))),
        "attachment" => return Some(emit(&commands::attachment::attachment(&args[1..], env))),
        "session" => return Some(emit(&commands::session::session(&args[1..], env))),
        "machine" => return Some(emit(&commands::machine::machine(&args[1..], env))),
        "discovery" => return Some(emit(&commands::discovery::discovery(&args[1..], env))),
        "project" => return Some(emit(&commands::project::project(&args[1..], env))),
        "desktop-update" => {
            return Some(emit(&commands::desktop_update::desktop_update(
                &args[1..],
                env,
            )));
        }
        "ask" => return Some(emit(&commands::ask::ask(&args[1..], env))),
        "watch" => {
            let stop = std::sync::atomic::AtomicBool::new(false);
            return Some(emit(&commands::watch::watch(
                &args[1..],
                env,
                &mut std::io::stdout().lock(),
                std::time::Duration::from_millis(500),
                &stop,
            )));
        }
        "api" => {
            let rest = &args[1..];
            if rest.first().map(String::as_str) == Some("--stdio") {
                return commands::transport::api_stdio(rest);
            }
            return Some(emit(&commands::api::api(rest, env)));
        }
        "status" => {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::hooks::status(args.get(1..).unwrap_or(&[]), env, &stdin)));
        }
        "statusline" if args.len() == 1 => {
            return Some(emit(&commands::hooks::statusline(&args[1..], env)));
        }
        "session-start" => {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::hooks::session_start(
                &args[1..],
                env,
                &stdin,
            )));
        }
        // When a paired native bootstrap envelope is present, leave `guard` to
        // the core so bootstrap validation stays authoritative (parity test).
        "guard"
            if args.get(1).map(String::as_str) == Some("--planner")
                && !env.contains_key("PACER_INTERNAL_NATIVE_BOOTSTRAP") =>
        {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::hooks::guard(&args[1..], env, &stdin)));
        }
        "report" => return Some(emit(&commands::report::report(&args[1..], env))),
        "_session-hook" => {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::report::session_hook(&args[1..], env, &stdin)));
        }
        "msg" => {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::msg::msg(&args[1..], env, &stdin)));
        }
        "tree" => {
            return Some(emit(&commands::msg::tree(&args[1..], env)));
        }
        "takeover" => {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::attach::takeover(&args[1..], env, &stdin)));
        }
        "attach" => {
            let stdin = read_raw_stdin();
            return Some(emit(&commands::attach::attach(&args[1..], env, &stdin)));
        }
        "serve" => {
            let exe = std::env::current_exe().ok()?;
            let exe = exe.canonicalize().unwrap_or(exe);
            let core = match resolve_core(env, &exe) {
                Ok(core) => core,
                Err(_) => return None,
            };
            return commands::transport::serve(args, env, &core, Path::new(&exe), &version());
        }
        _ => {}
    }
    if !is_known(cmd) {
        return Some(emit(&CmdResult::fail(2, usage::unknown(cmd))));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clap_router_knows_every_command_without_generating_messages() {
        for name in NAMES {
            assert!(is_known(name), "{name}");
        }
        assert!(!is_known("frobnicate"));
        let command = &*ROUTER;
        assert!(command.is_disable_help_flag_set());
        assert!(command.is_disable_help_subcommand_set());
        assert!(command.is_disable_version_flag_set());
    }
}
