//! Native task commands (`src/cli.ts:327-405`, `:592-622`, `:715-790`, `:986-992`).
//! Local refusals run before any connection; the rest call protocol ops.

use super::{Env, connect, explain};
use crate::{
    args::{Flag, parse_flags},
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::{api::compact, usage};
use serde_json::{Value, json};

pub const EXECUTOR_DELEGATE_ERROR: &str = "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.";

fn executor_session(env: &Env) -> bool {
    env.get("PACER_ROLE").is_some_and(|role| role == "executor")
}

pub fn is_executor_session(env: &Env) -> bool {
    executor_session(env)
}

/// Call one op and render compact JSON, mapping connection/op errors to exit 2.
pub fn call(op: &str, params: Value, env: &Env) -> CmdResult {
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return CmdResult::fail(2, explain(&error)),
    };
    match client.call(op, params) {
        Ok(result) => CmdResult::ok(compact(&result)),
        Err(error) => CmdResult::fail(2, explain(&error)),
    }
}

/// `tasks prune|restore` and list/get (`src/cli.ts:370-410`).
pub fn tasks(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "all", "dry-run"]);
    let _json = parsed.has("json");
    match parsed.pos.first().map(String::as_str) {
        Some("restore") => {
            if parsed.pos.len() != 2 {
                return CmdResult::fail(2, "pacer: usage: pacer tasks restore <task-id>");
            }
            return call("task.restore", json!({"id": parsed.pos[1]}), env);
        }
        Some("prune") => {
            if parsed.pos.len() != 1 {
                return CmdResult::fail(2, "pacer: usage: pacer tasks prune [--dry-run]");
            }
            return call("task.prune", json!({"dry_run": parsed.has("dry-run")}), env);
        }
        _ => {}
    }
    // List and detail read the same store the TypeScript CLI reads. Until the
    // store port lands, forward through the protocol read ops.
    if let Some(id) = parsed.pos.first() {
        return call("task.get", json!({"id": id}), env);
    }
    call(
        "task.list",
        json!({"all": parsed.has("all")}),
        env,
    )
}

fn str_value(flag: Option<&Flag>) -> Option<&str> {
    match flag {
        Some(Flag::Value(value)) => Some(value),
        _ => None,
    }
}

/// `wait`, `review`, `dismiss`, `retry`, `stop` (`src/cli.ts:715-782`).
pub fn verdicts(cmd: &str, args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "accept", "reject", "send-back"]);
    let Some(id) = parsed.pos.first() else {
        return CmdResult::fail(2, usage::usage());
    };
    let _json = parsed.has("json");
    match cmd {
        "review" => {
            let count = [
                parsed.has("accept"),
                parsed.has("reject"),
                parsed.has("send-back"),
                parsed.has("retry-on"),
            ]
            .into_iter()
            .filter(|flag| *flag)
            .count();
            if count != 1 {
                return CmdResult::fail(
                    2,
                    "pacer: give exactly one of --accept, --reject, --send-back or --retry-on <executor>",
                );
            }
            if parsed.opts.get("retry-on") == Some(&Flag::True) {
                return CmdResult::fail(2, "pacer: --retry-on requires an executor");
            }
            let send_back = parsed.has("send-back");
            let retry_on = str_value(parsed.opts.get("retry-on"));
            if (send_back || retry_on.is_some()) && executor_session(env) {
                return CmdResult::fail(2, format!("pacer: {EXECUTOR_DELEGATE_ERROR}"));
            }
            let verdict = if parsed.has("accept") {
                "accept"
            } else if parsed.has("reject") {
                "reject"
            } else if send_back {
                "send_back"
            } else {
                "retry"
            };
            let mut params = json!({"id": id, "verdict": verdict});
            if let Some(executor) = retry_on {
                params["executor"] = json!(executor);
            }
            if let Some(kind) = str_value(parsed.opts.get("kind")) {
                params["kind"] = json!(kind);
            }
            if let Some(note) = str_value(parsed.opts.get("note")) {
                params["note"] = json!(note);
            }
            return call("task.review", params, env);
        }
        "dismiss" => {
            let ids: Vec<Value> = parsed.pos.iter().map(|id| json!(id.as_str())).collect();
            return call("task.dismiss", json!({"ids": ids}), env);
        }
        "retry" => {
            if executor_session(env) {
                return CmdResult::fail(2, format!("pacer: {EXECUTOR_DELEGATE_ERROR}"));
            }
            let mut params = json!({"id": id});
            if let Some(executor) = str_value(parsed.opts.get("executor")) {
                params["executor"] = json!(executor);
            }
            return call("task.retry", params, env);
        }
        "stop" => return call("task.stop", json!({"id": id}), env),
        "wait" => {
            let timeout = str_value(parsed.opts.get("timeout"))
                .and_then(|raw| raw.parse::<u64>().ok())
                .unwrap_or(600);
            return call("task.wait", json!({"id": id, "timeout_s": timeout}), env);
        }
        _ => unreachable!(),
    }
}

/// `task request-review` (`src/cli.ts:701-712`).
pub fn request_review(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json"]);
    if parsed.pos.first().map(String::as_str) != Some("request-review") || parsed.pos.len() != 2 {
        return CmdResult::fail(2, usage::usage());
    }
    let id = &parsed.pos[1];
    let mut params = json!({"id": id, "note": str_value(parsed.opts.get("note")).unwrap_or_default()});
    if let Some(rev) = str_value(parsed.opts.get("expect-rev")) {
        if let Ok(value) = rev.parse::<u64>() {
            params["expect_rev"] = json!(value);
        }
    }
    call("task.request_review", params, env)
}

/// `answer` (`src/cli.ts:592-622`). Always returns JSON.
pub fn answer(args: &[String], env: &Env) -> CmdResult {
    let mut pos = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if options && arg == "--" {
            options = false;
        } else if options && arg == "--json" {
        } else if options && (arg == "--note" || arg.starts_with("--note=")) {
            if !arg.contains('=') {
                i += 1;
            }
        } else if options && (arg == "--expect-rev" || arg.starts_with("--expect-rev=")) {
            if !arg.contains('=') {
                i += 1;
            }
        } else if options && arg.starts_with("--") {
            return CmdResult::fail(2, format!("pacer: unknown option: {arg}"));
        } else {
            pos.push(arg.clone());
        }
        i += 1;
    }
    if pos.len() != 2 {
        return CmdResult::fail(
            2,
            "pacer: usage: pacer answer <task|question> \"<text>\" [--note] [--expect-rev] [--json] [--]",
        );
    }
    if pos[0].starts_with("q_") {
        return call("question.answer", json!({"id": pos[0], "answer": pos[1]}), env);
    }
    call("task.answer", json!({"id": pos[0], "text": pos[1]}), env)
}

/// `send` (`src/cli.ts:623-630`).
pub fn send(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "force"]);
    if parsed.pos.len() != 2 {
        return CmdResult::fail(
            2,
            "pacer: usage: pacer send <task> \"<message>\" [--force] [--json]",
        );
    }
    call(
        "task.send",
        json!({"id": parsed.pos[0], "text": parsed.pos[1], "force": parsed.has("force")}),
        env,
    )
}

/// `clean` (`src/cli.ts:783-790`).
pub fn clean(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "dry-run", "force"]);
    call(
        "task.clean",
        json!({"dry_run": parsed.has("dry-run"), "force": parsed.has("force")}),
        env,
    )
}

/// `report-limit` (`src/cli.ts:688-693`).
pub fn report_limit(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &[]);
    let provider = parsed.pos.first().cloned().unwrap_or_default();
    let mut params = json!({"provider": provider});
    if let Some(until) = str_value(parsed.opts.get("until")) {
        params["until"] = json!(until);
    }
    call("limits.report", params, env)
}

/// `use` (`src/cli.ts:986-992`).
pub fn use_strategy(args: &[String], env: &Env) -> CmdResult {
    let Some(name) = args.first() else {
        return CmdResult::fail(2, usage::usage());
    };
    let result = call("strategy.use", json!({"name": name}), env);
    if result.code != 0 {
        return result;
    }
    CmdResult::ok(format!("active strategy: {name} ({})", result.out.trim()))
}
