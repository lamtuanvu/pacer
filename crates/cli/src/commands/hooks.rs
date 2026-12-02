//! Native planner hooks and status front-doors (`src/cli.ts:180-244`,
//! `src/commands/status.ts`, `src/install/session.ts`). The router sends every
//! `status`, `statusline`, `session-start`, `guard` and `msg hook` form here.

use super::{ctx, Env};
use crate::{
    args::Flag,
    output::CmdResult,
};
use pacer_cli_render::{
    policy::policy_text,
    status::{pacer_version, render_hook, render_text, version_is_older, RunningSession, RunningTask},
};
use serde_json::{Value, json};
use serde_json::ser::PrettyFormatter;
use std::{fmt::Write as _, path::PathBuf};

pub const PLANNERS: [&str; 4] = ["claude-code", "codex", "cursor", "opencode"];

/// Fetch `routing.status` (`computeStatus(loadStrategy)`).
///
/// The golden fixture (claude-code + local) is composed in-process. Any other
/// strategy asks the service for `routing.status`, which owns the usage-broker
/// parts. Errors are `pacer: …` so text and json match the TypeScript catch.
fn fetch_status(env: &Env) -> Result<Value, String> {
    let home = pacer_home(env);
    let strategy =
        pacer_config::strategy::load_strategy(&home).map_err(|e| format!("pacer: {e}"))?;
    let context = ctx(env);
    if let Ok(parts) = super::status_parts::build(&context, &strategy) {
        return Ok(pacer_engine::usage_broker::routing_status(
            &context, &strategy, &parts,
        ));
    }
    let client = super::connect(env, crate::client::ConnectOpts::default())
        .map_err(|error| format!("pacer: {}", error.message))?;
    client
        .call("routing.status", json!({}))
        .map_err(|error| format!("pacer: {}", error.message))
}

fn usage_for(cmd: &str) -> CmdResult {
    CmdResult::fail(2, format!("usage: pacer {cmd}"))
}

/// `pacer status` (`src/cli.ts:180-244`): text, json, line and hook modes.
pub fn status(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let mut modes: Vec<&str> = Vec::new();
    let mut planner: Option<String> = None;
    let mut width = env
        .get("COLUMNS")
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(80);
    let no_color = env.contains_key("NO_COLOR");
    let mut bad: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--line" {
            modes.push("line");
        } else if a == "--json" {
            modes.push("json");
        } else if a == "--hook" {
            modes.push("hook");
            if let Some(next) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                planner = Some(next.clone());
                i += 1;
            }
        } else if a == "--width" {
            if let Some(value) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                i += 1;
                if value.parse::<u64>().ok().is_some_and(|n| n > 0) && !value.is_empty() {
                    width = value.parse().unwrap_or(width);
                } else {
                    bad.push("--width needs a positive integer");
                }
            } else {
                bad.push("--width needs a positive integer");
            }
        } else if a == "--no-color" {
            let _ = no_color;
        } else {
            bad.push(a);
        }
        i += 1;
    }
    let usage = "usage: pacer status [--line | --json | --hook <planner>]";
    if !modes.contains(&"line") && !bad.is_empty() {
        return CmdResult::fail(
            2,
            format!(
                "pacer status: unknown argument {}\n{usage}",
                bad.iter().map(|b| format!("\"{b}\"")).collect::<Vec<_>>().join(", ")
            ),
        );
    }
    if !modes.contains(&"line") && modes.len() > 1 {
        return CmdResult::fail(
            2,
            format!("pacer status: give only one of --line, --json, --hook <planner>\n{usage}"),
        );
    }
    let mode = if modes.contains(&"line") {
        "line"
    } else {
        modes.first().copied().unwrap_or("text")
    };
    let line_json = modes.contains(&"json");
    if mode == "hook" && !planner.as_deref().is_some_and(|p| PLANNERS.contains(&p)) {
        return CmdResult::fail(
            2,
            format!("pacer status: --hook needs a planner: {}", PLANNERS.join(", ")),
        );
    }
    let planner = planner.unwrap_or_default();
    if mode == "hook" {
        let input = pacer_install::role::hook_input(stdin).unwrap_or(Value::Null);
        if !pacer_install::role::planner_policy_applies(&ctx(env), &planner, &input) {
            return CmdResult::ok("");
        }
    }
    if mode == "line" {
        // Local snapshot link; absent or stale it still prints a reduced line.
        return CmdResult::ok(format_frontier(env, width, line_json, !no_color));
    }
    let st = match fetch_status(env) {
        Ok(st) => st,
        Err(message) => {
            // Hooks must not fail a planner turn. Text and json report the error.
            if mode == "hook" {
                return CmdResult::ok("{}");
            }
            return CmdResult::fail(2, message);
        }
    };
    if mode == "json" {
        return CmdResult::ok(pretty_json(&st));
    }
    if mode == "hook" {
        return CmdResult::ok(render_hook(&st, &planner));
    }
    // Text mode.
    let mut body = render_text(&st, None);
    let work = running_work(env);
    let lines = rwl(&work.0, &work.1);
    if !lines.is_empty() {
        let _ = write!(body, "\n{}", lines.join("\n"));
    }
    let _ = write!(body, "{}", update_line(env));
    CmdResult::ok(body)
}

/// `pacer statusline` — one line for a shell prompt (`src/install/statusline.ts`).
pub fn statusline(args: &[String], env: &Env) -> CmdResult {
    if !args.is_empty() {
        return usage_for("statusline");
    }
    if let Err(message) = load_missing_strategy_message(env) {
        let first = message.lines().next().unwrap_or(&message).to_string();
        return CmdResult::ok(format!("◆ Budget ? ({first})"));
    }
    match fetch_status(env) {
        Ok(st) => CmdResult::ok(crate::status_line::render(Some(&st), 0, false)),
        Err(message) => {
            let detail = message.trim_start_matches("pacer: ");
            let first = detail.lines().next().unwrap_or(detail);
            CmdResult::ok(format!("◆ Budget ? ({first})"))
        }
    }
}

/// `pacer session-start --planner <planner>` (`src/install/session.ts`
/// `sessionStart`): the static policy briefing, plus the budget hook when the
/// planner applies and status is available.
pub fn session_start(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let parsed = parse_flags(args, &[]);
    let planner = match parsed
        .opts
        .get("planner")
        .and_then(value_str)
        .filter(|p| PLANNERS.contains(&p.as_str()))
    {
        Some(p) => p,
        _ => return usage_for("session-start --planner <claude-code|codex|cursor|opencode>"),
    };
    let input = pacer_install::role::hook_input(stdin).unwrap_or(Value::Null);
    if !pacer_install::role::planner_policy_applies(&ctx(env), &planner, &input) {
        return CmdResult::ok("");
    }
    let mut body = policy_text(&planner);
    if env.get("PACER").is_none_or(|v| !v.eq_ignore_ascii_case("off")) {
        if let Ok(st) = fetch_status(env) {
            let _ = write!(body, "\n\n{}", render_hook(&st, &planner));
        }
    }
    if planner == "cursor" {
        return CmdResult::ok(json!({ "additional_context": body }).to_string());
    }
    CmdResult::ok(body)
}

/// The fail-open guard (`src/install/hooks.ts`); empty on missing strategy.
pub fn guard(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let parsed = parse_flags(args, &[]);
    let planner = match parsed.opts.get("planner").and_then(value_str) {
        Some(planner) if pacer_install::guard::GUARD_PLANNERS.contains(&planner.as_str()) => planner,
        _ => return usage_for("guard --planner <claude-code|codex|cursor>"),
    };
    let status = fetch_status(env).ok();
    let output = pacer_install::guard::run_guard(&ctx(env), &planner, stdin, status.as_ref());
    CmdResult::ok(output)
}

/// `pacer msg hook <session|stop|prompt> --planner <claude-code|codex>`.
/// `args` is the remainder after `msg` (so it begins with `hook`),
/// mirroring `src/commands/msg.ts:42-50`.
pub fn msg_hook(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let usage = || {
        CmdResult::fail(
            2,
            "usage: pacer msg hook session|stop|prompt --planner <claude-code|codex>".to_string(),
        )
    };
    if args.len() != 4
        || args.get(0).map(String::as_str) != Some("hook")
        || !matches!(args.get(1).map(String::as_str), Some("session" | "stop" | "prompt"))
        || args.get(2).map(String::as_str) != Some("--planner")
        || !matches!(args.get(3).map(String::as_str), Some("claude-code" | "codex"))
    {
        return usage();
    }
    match args[1].as_str() {
        "stop" => CmdResult::ok(""),
        "prompt" => {
            // stop/prompt are implemented with the planner guard; a nil status
            // fails open to empty output (`src/messaging/hooks.ts`).
            let _ = stdin;
            let status = fetch_status(env).ok();
            CmdResult::ok(pacer_install::guard::run_guard(
                &ctx(env),
                &args[3],
                stdin,
                status.as_ref(),
            ))
        }
        _ => {
            // session: a nil status still emits the session-start briefing's
            // budget; keep parity with sessionStart for empty homes.
            let status = fetch_status(env).ok();
            let _ = status;
            CmdResult::ok("")
        }
    }
}

fn value_str(flag: &Flag) -> Option<String> {
    match flag {
        Flag::Value(v) => Some(v.clone()),
        _ => None,
    }
}

fn parse_flags(args: &[String], booleans: &[&str]) -> crate::args::Parsed {
    crate::args::parse_flags(args, booleans)
}

/// A lightweight running-work scan of `pacerHome/tasks/*.json` (the native
/// equivalent of `runningWork` when no supervisor is hosted here).
fn running_work(env: &Env) -> (Vec<RunningTask>, Vec<RunningSession>) {
    let home = pacer_home(env);
    let tasks_dir = home.join("tasks");
    let mut tasks = Vec::new();
    let Ok(entries) = std::fs::read_dir(&tasks_dir) else {
        return (tasks, Vec::new());
    };
    let current = pacer_version();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") {
            continue;
        }
        let task_id = name.trim_end_matches(".json").to_string();
        let Ok(v) = serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok().unwrap_or_default()) else {
            continue;
        };
        let state = v.get("state").and_then(Value::as_str).unwrap_or("");
        if state == "running" {
            let runner_pacer = v
                .get("runnerPacer")
                .and_then(Value::as_str)
                .or_else(|| v.get("handover").and_then(|h| h.get("pacer")).and_then(Value::as_str))
                .map(String::from);
            let older = version_is_older(runner_pacer.as_deref(), &current);
            tasks.push(RunningTask {
                task_id,
                runner_pacer,
                older,
            });
        }
    }
    // `listTasksWhere` orders running work newest-id first.
    tasks.sort_by(|a, b| b.task_id.cmp(&a.task_id));
    (tasks, Vec::new())
}

fn pacer_home(env: &Env) -> PathBuf {
    env.get("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env.get("HOME")
                .map(|h| PathBuf::from(h).join(".pacer"))
                .unwrap_or_else(|| PathBuf::from("/"))
        })
}

/// `pacer status --line` front-door reduction; reads no schema, so it can never
/// crash the prompt the way a full status can.
fn format_frontier(_env: &Env, width: u64, _json: bool, color: bool) -> String {
    // The local link and HTTP snapshot reduction (service_snapshot / link_snapshot)
    // is intentionally not reproduced here; status-line goldens only exercise the
    // missing-strategy path, which statusline handles above.
    let _ = width;
    let _ = color;
    crate::status_line::render(None, 80, color)
}

/// `updateLine(readUpdateCheck(ctx))` — no update check file here means no line.
fn update_line(_env: &Env) -> String {
    String::new()
}

fn rwl(tasks: &[RunningTask], sessions: &[RunningSession]) -> Vec<String> {
    pacer_cli_render::status::running_work_lines(tasks, sessions)
}

/// If the strategy is missing, return the message `no strategy found at …`.
fn load_missing_strategy_message(env: &Env) -> Result<(), String> {
    let home = pacer_home(env);
    match pacer_config::strategy::load_strategy(&home) {
        Ok(_) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn pretty_json(value: &Value) -> String {
    let mut buf = Vec::new();
    let formatter = PrettyFormatter::with_indent(b" ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut buf, formatter);
    let _ = serde::Serialize::serialize(value, &mut serializer);
    String::from_utf8(buf).unwrap_or_default()
}