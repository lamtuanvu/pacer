//! Native task commands (`src/cli.ts:327-405`, `:592-622`, `:715-790`, `:986-992`).
//! Local refusals run before any connection; the rest call protocol ops.

use super::{Env, connect, explain};
use crate::{
    args::{Flag, parse_flags},
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::{
    api::{compact, pretty_indent as pretty},
    usage,
};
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
    call_both(op, params, env, true, |result| compact(result), |result| compact(result))
}

/// Call one op and pretty-print its result with the given indent.
pub fn call_pretty(op: &str, params: Value, env: &Env, indent: usize) -> CmdResult {
    call_both(
        op,
        params,
        env,
        true,
        |result| pretty(result, indent),
        |result| pretty(result, indent),
    )
}

/// Call one op with separate JSON and text renderers.
fn call_both(
    op: &str,
    params: Value,
    env: &Env,
    json: bool,
    json_render: impl FnOnce(&Value) -> String,
    text_render: impl FnOnce(&Value) -> String,
) -> CmdResult {
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return CmdResult::fail(2, explain(&error)),
    };
    match client.call(op, params) {
        Ok(result) => CmdResult::ok(if json {
            json_render(&result)
        } else {
            text_render(&result)
        }),
        Err(error) => CmdResult::fail(2, explain(&error)),
    }
}

/// Select the JSON or text renderer for `tasks`.
fn call_render(
    op: &str,
    params: Value,
    env: &Env,
    json: bool,
    json_render: impl FnOnce(&Value) -> String,
    text_render: impl FnOnce(&Value) -> String,
) -> CmdResult {
    call_both(op, params, env, json, json_render, text_render)
}

fn field(result: &Value, key: &str) -> String {
    match result.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        _ => String::new(),
    }
}

/// `dismiss` keeps both streams: dismissed ids on stdout, unknown ids on stderr.
fn dismiss(ids: &[Value], env: &Env) -> CmdResult {
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return CmdResult::fail(2, explain(&error)),
    };
    match client.call("task.dismiss", json!({"ids": ids})) {
        Ok(result) => {
            let out = result
                .get("dismissed")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .map(|row| format!("{} dismissed", field(row, "id")))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let unknown = result.get("unknown").and_then(Value::as_array).cloned().unwrap_or_default();
            let err = unknown
                .iter()
                .map(|id| format!("pacer: unknown task {}", id.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join("\n");
            CmdResult {
                code: if unknown.is_empty() { 0 } else { 2 },
                out,
                err,
                ..CmdResult::default()
            }
        }
        Err(error) => CmdResult::fail(2, explain(&error)),
    }
}

/// `tasks prune|restore` and list/get (`src/cli.ts:370-410`).
pub fn tasks(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "all", "dry-run"]);
    let json = parsed.has("json");
    match parsed.pos.first().map(String::as_str) {
        Some("restore") => {
            if parsed.pos.len() != 2 {
                return CmdResult::fail(2, "pacer: usage: pacer tasks restore <task-id>");
            }
            let id = parsed.pos[1].clone();
            return call_both(
                "task.restore",
                json!({"id": id}),
                env,
                json,
                |result| pretty(result, 1),
                move |_result| format!("restored {id}"),
            );
        }
        Some("prune") => {
            if parsed.pos.len() != 1 {
                return CmdResult::fail(2, "pacer: usage: pacer tasks prune [--dry-run]");
            }
            let dry = parsed.has("dry-run");
            return call_both(
                "task.prune",
                json!({"dry_run": dry}),
                env,
                json,
                |result| pretty(result, 1),
                move |result| {
                    let mut lines: Vec<String> = result
                        .get("tasks")
                        .and_then(Value::as_array)
                        .map(|tasks| {
                            tasks
                                .iter()
                                .flat_map(|task| {
                                    let mut rows = vec![format!(
                                        "{} -> {}",
                                        field(task, "id"),
                                        field(task, "archivePath")
                                    )];
                                    rows.extend(
                                        task.get("files")
                                            .and_then(Value::as_array)
                                            .map(|files| {
                                                files
                                                    .iter()
                                                    .map(|file| format!("  {}", file.as_str().unwrap_or_default()))
                                                    .collect::<Vec<_>>()
                                            })
                                            .unwrap_or_default(),
                                    );
                                    rows
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let count = result.get("tasks").and_then(Value::as_array).map_or(0, Vec::len);
                    lines.push(format!(
                        "{} {} tasks; {} bytes saved; {} bytes removed from working set",
                        if dry { "would archive" } else { "archived" },
                        count,
                        result.get("bytesSaved").and_then(Value::as_i64).unwrap_or_default(),
                        result.get("workingSetBytes").and_then(Value::as_i64).unwrap_or_default()
                    ));
                    lines.join("\n")
                },
            );
        }
        _ => {}
    }
    // List and detail read the same store the TypeScript CLI reads.
    if let Some(id) = parsed.pos.first() {
        return call_render(
            "task.get",
            json!({"id": id}),
            env,
            json,
            |result| pacer_cli_render::api::pretty_indent(&pacer_cli_render::task::summarize_task(result), 1),
            |result| {
                let mut text = pacer_cli_render::task::render_task(result);
                if result.get("state").and_then(Value::as_str) == Some("running") {
                    let control = result.get("controlProgress").and_then(Value::as_str).unwrap_or_default();
                    if !control.is_empty() {
                        text.push('\n');
                        text.push_str(control);
                    }
                }
                text
            },
        );
    }
    call_render(
        "task.list",
        json!({"all": parsed.has("all")}),
        env,
        json,
        |result| {
            let rows = result.as_array().cloned().unwrap_or_default();
            pacer_cli_render::api::pretty_indent(
                &Value::Array(rows.iter().map(pacer_cli_render::task::summarize_task).collect()),
                1,
            )
        },
        |result| {
            let rows = result.as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                return "no tasks yet".to_owned();
            }
            rows.iter()
                .map(|task| {
                    pacer_cli_render::task::task_row(
                        task,
                        task.get("controlProgress").and_then(Value::as_str).unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        },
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
    let json = parsed.has("json");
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
            let id = id.clone();
            return call_both(
                "task.review",
                params,
                env,
                json,
                |result| compact(result),
                move |result| {
                    if result.get("merge").and_then(Value::as_str) == Some("conflict") {
                        format!(
                            "{id} merge conflict  {}",
                            field(result, "resolution_task")
                        )
                        .trim_end()
                        .to_owned()
                    } else {
                        format!("{id} reviewed")
                    }
                },
            );
        }
        "dismiss" => {
            let ids: Vec<Value> = parsed.pos.iter().map(|id| json!(id.as_str())).collect();
            return dismiss(&ids, env);
        }
        "retry" => {
            if executor_session(env) {
                return CmdResult::fail(2, format!("pacer: {EXECUTOR_DELEGATE_ERROR}"));
            }
            let mut params = json!({"id": id});
            if let Some(executor) = str_value(parsed.opts.get("executor")) {
                params["executor"] = json!(executor);
            }
            let id = id.clone();
            return call_both(
                "task.retry",
                params,
                env,
                json,
                |result| pretty(&result.get("retry").cloned().unwrap_or_else(|| result.clone()), 1),
                move |result| {
                    let retry = result.get("retry").unwrap_or(result);
                    if result.get("managed").and_then(Value::as_bool).unwrap_or(false) {
                        format!("{id} queued (managed retry)")
                    } else {
                        format!(
                            "{} queued (retry of {})",
                            field(retry, "id"),
                            field(result.get("of").unwrap_or(retry), "id")
                        )
                    }
                },
            );
        }
        "stop" => {
            let id = id.clone();
            return call_both(
                "task.stop",
                json!({"id": id}),
                env,
                json,
                |result| pretty(result, 1),
                move |result| {
                    let stopped_id = if field(result, "id").is_empty() { id } else { field(result, "id") };
                    let state = field(result, "state");
                    format!("{stopped_id} {}", if state.is_empty() { "stopped" } else { &state })
                },
            );
        }
        "wait" => {
            let timeout = str_value(parsed.opts.get("timeout"))
                .and_then(|raw| raw.parse::<u64>().ok())
                .unwrap_or(600);
            return call_both(
                "task.wait",
                json!({"id": id, "timeout_s": timeout}),
                env,
                json,
                |result| pretty(&pacer_cli_render::task::summarize_task(result), 1),
                |result| pacer_cli_render::task::render_task(result),
            );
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
    let id = id.clone();
    let json = parsed.has("json");
    call_both(
        "task.request_review",
        params,
        env,
        json,
        |result| compact(result),
        move |_result| format!("{id} review requested"),
    )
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
    let id = parsed.pos[0].clone();
    let json = parsed.has("json");
    call_both(
        "task.send",
        json!({"id": parsed.pos[0], "text": parsed.pos[1], "force": parsed.has("force")}),
        env,
        json,
        |result| compact(result),
        move |_result| format!("sent to {id}"),
    )
}

/// `clean` (`src/cli.ts:783-790`).
pub fn clean(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &["json", "dry-run", "force"]);
    let json = parsed.has("json");
    let dry = parsed.has("dry-run");
    call_both(
        "task.clean",
        json!({"dry_run": dry, "force": parsed.has("force")}),
        env,
        json,
        |result| compact(result),
        move |result| {
            let mut lines: Vec<String> = result
                .get("removed")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .map(|id| {
                            format!(
                                "{} {}",
                                id.as_str().unwrap_or_default(),
                                if dry { "would be removed" } else { "removed" }
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            lines.extend(
                result
                    .get("kept")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .map(|row| format!("{} kept: {}", field(row, "id"), field(row, "reason")))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            );
            if lines.is_empty() { "nothing to clean".to_owned() } else { lines.join("\n") }
        },
    )
}

/// `report-limit` (`src/cli.ts:688-693`).
pub fn report_limit(args: &[String], env: &Env) -> CmdResult {
    let parsed = parse_flags(args, &[]);
    let provider = parsed.pos.first().cloned().unwrap_or_default();
    let mut params = json!({"provider": provider});
    if let Some(until) = str_value(parsed.opts.get("until")) {
        if let Ok(value) = until.parse::<i64>() {
            params["until"] = json!(value);
        } else if let Ok(value) = until.parse::<f64>() {
            params["until"] = json!(value);
        }
    }
    call_both(
        "limits.report",
        params,
        env,
        false,
        |result| compact(result),
        |result| format!("{} exhausted until {}", field(result, "provider"), field(result, "exhaustedUntil")),
    )
}

/// `use` (`src/cli.ts:986-992`).
pub fn use_strategy(args: &[String], env: &Env) -> CmdResult {
    let Some(name) = args.first() else {
        return CmdResult::fail(2, usage::usage());
    };
    call_both(
        "strategy.use",
        json!({"name": name}),
        env,
        false,
        |result| compact(result),
        |result| {
            let strategy_name = field(result, "name");
            format!(
                "active strategy: {} ({})",
                if strategy_name.is_empty() { name } else { &strategy_name },
                field(result, "path")
            )
        },
    )
}
