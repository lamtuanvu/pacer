//! Native `msg` and `tree` commands (`src/commands/msg.ts:39-113`).
//! Identity and participant come from the transport; the rest call
//! `msg.*` / `tree.*` / `project.messaging.*` protocol ops.

use super::{Env, connect};
use crate::{
    args::command_args,
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::api::pretty_indent;
use serde_json::{Value, json};

const MSG_USAGE: &str = "usage: pacer msg send|inbox|log|read|confirm|close|policy|hook";
const HOOK_USAGE: &str = "usage: pacer msg hook session|stop|prompt --planner <claude-code|codex>";

/// `target` (`src/commands/msg.ts:15`): task ids are addressed as `task:<id>`.
fn target(id: &str) -> String {
    if is_task(id) {
        format!("task:{id}")
    } else {
        id.to_owned()
    }
}

/// The `t-YYYYMMDD-HHMMSS-hhhh` task id shape (`src/commands/msg.ts:14`).
fn is_task(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 22
        && &bytes[..2] == b"t-"
        && bytes[10] == b'-'
        && bytes[17] == b'-'
        && bytes[2..10].iter().all(u8::is_ascii_digit)
        && bytes[11..17].iter().all(u8::is_ascii_digit)
        && bytes[18..].iter().all(u8::is_ascii_hexdigit)
}

const NO_REPLY: &[(&str, &str)] = &[
    (
        "no_session",
        "the task has no session that a message turn can resume; the message stays pending",
    ),
    (
        "cap",
        "the task tree reached its turn limit; the message stays pending",
    ),
    ("closed", "the task is closed for messages"),
    (
        "held",
        "the message waits for human confirmation (pacer msg confirm)",
    ),
    (
        "live_unavailable",
        "the conversation has ended; the message stays pending",
    ),
];

fn no_reply(reason: &str) -> Option<&'static str> {
    NO_REPLY
        .iter()
        .find(|(key, _)| *key == reason)
        .map(|(_, value)| *value)
}

fn show(messages: &Value) -> String {
    let rows = messages.as_array();
    if rows.map_or(true, Vec::is_empty) {
        return "(no messages)".into();
    }
    let mut out = String::new();
    for m in rows.iter().flat_map(|rows| rows.iter()) {
        let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
        let kind = m
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let from = m
            .get("from")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let to = m.get("to").and_then(Value::as_str).unwrap_or_default();
        let body = m
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default();
        out.push_str(&format!("{id}  {kind}  {from} -> {to}\n{body}\n"));
    }
    out
}

/// Call one op with a `Value` params map.
fn call(env: &Env, op: &str, params: Value) -> Result<Value, super::ApiError> {
    let client = connect(env, ConnectOpts::default())?;
    client.call(op, params)
}

fn out(json: bool, value: &Value, text: String) -> CmdResult {
    if json {
        CmdResult::ok(pretty_indent(value, 2))
    } else {
        CmdResult::ok(text)
    }
}

/// `fail` (`src/commands/msg.ts:33-37`): maps the API error message onto
/// stderr at exit 2.
fn fail(error: &super::ApiError) -> CmdResult {
    CmdResult::fail(2, super::explain(error))
}

pub fn msg(args: &[String], env: &Env) -> CmdResult {
    let Some(sub) = args.first().map(String::as_str) else {
        return CmdResult::fail(2, MSG_USAGE);
    };
    if sub == "hook" {
        return msg_hook(&args[1..], env);
    }
    // commandArgs (values, booleans) from `src/commands/msg.ts:51`.
    let parsed = match command_args(
        &args[1..],
        &[
            "answer",
            "request-id",
            "task",
            "from",
            "to",
            "kind",
            "timeout",
            "project",
            "set-file",
            "expect-rev",
        ],
        &["question", "wait", "json", "all", "check", "remove"],
    ) {
        Ok(parsed) => parsed,
        Err(message) => return CmdResult::fail(2, format!("pacer: {message}")),
    };
    let json = parsed.has("json");
    let pos = &parsed.pos;
    let str = |key: &str| parsed.str(key);
    match sub {
        "send" => {
            let mut positionals = pos.clone();
            if let Some(to) = str("to") {
                if positionals.len() == 1 {
                    positionals.insert(0, to.to_owned());
                }
            }
            if positionals.len() != 2 {
                return CmdResult::fail(
                    2,
                    "usage: pacer msg send <task|participant> | --to <participant> \"<text>\" [--question] [--answer <id>] [--request-id <k>] [--wait] [--json]",
                );
            }
            let kind = if str("answer").is_some() {
                "answer"
            } else if parsed.has("question") {
                "question"
            } else {
                "message"
            };
            let mut params = json!({
                "to": target(&positionals[0]),
                "body": positionals[1],
                "kind": kind,
            });
            if let Some(answer) = str("answer") {
                params["reply_to"] = json!(answer);
            }
            if let Some(request_id) = str("request-id") {
                params["request_id"] = json!(request_id);
            }
            let result = match call(env, "msg.send", params) {
                Ok(result) => result,
                Err(error) => return fail(&error),
            };
            let held = result
                .get("hold")
                .and_then(|hold| hold.get("reason"))
                .and_then(Value::as_str)
                .map(|reason| format!("held by project policy: {reason}; the message stays pending"));
            if !parsed.has("wait") {
                let id = result
                    .get("message")
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let delivery = result
                    .get("delivery")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return out(
                    json,
                    &result,
                    format!("sent {id} ({delivery}){}", held.map_or(String::new(), |h| format!(": {h}"))),
                );
            }
            let why = held
                .as_deref()
                .or_else(|| result.get("delivery").and_then(Value::as_str).and_then(no_reply));
            if let Some(why) = why {
                let delivery = result
                    .get("delivery")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let sent = &result;
                let full = json!({ "sent": sent, "reply": null, "reason": format!("{delivery}: {why}") });
                return out(
                    json,
                    &full,
                    format!(
                        "sent {} ({}); not waiting: {why}",
                        result
                            .get("message")
                            .and_then(|m| m.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                        delivery
                    ),
                );
            }
            let timeout = parsed.str("timeout").and_then(parse_f64).unwrap_or(600.0);
            let waited = match call(
                env,
                "msg.wait",
                json!({
                    "reply_to": result.get("message").and_then(|m| m.get("id")).cloned().unwrap_or_default(),
                    "timeout_s": timeout,
                }),
            ) {
                Ok(waited) => waited,
                Err(error) => return fail(&error),
            };
            let full = json!({ "sent": result, "reply": waited });
            out(json, &full, show(waited.get("messages").unwrap_or(&Value::Null)))
        }
        "inbox" => {
            let result = if parsed.has("wait") {
                let timeout = parsed.str("timeout").and_then(parse_f64).unwrap_or(600.0);
                call(env, "msg.wait", json!({ "timeout_s": timeout }))
            } else {
                call(
                    env,
                    "msg.inbox",
                    json!({ "unread_only": !parsed.has("all") }),
                )
            };
            match result {
                Ok(result) => {
                    let participant = result
                        .get("participant")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let text = format!("inbox for {participant}\n\n{}", show(result.get("messages").unwrap_or(&Value::Null)));
                    out(json, &result, text)
                }
                Err(error) => fail(&error),
            }
        }
        "log" => {
            let params = match pos.first() {
                Some(task) => json!({ "task": task }),
                None => json!({}),
            };
            match call(env, "msg.log", params) {
                Ok(result) => out(json, &result, show(result.get("messages").unwrap_or(&Value::Null))),
                Err(error) => fail(&error),
            }
        }
        "read" => match call(env, "msg.read", json!({ "ids": pos })) {
            Ok(result) => {
                let n = result.get("read").and_then(Value::as_u64).unwrap_or(0);
                out(json, &result, format!("marked {n} read"))
            }
            Err(error) => fail(&error),
        },
        "confirm" => {
            let params = match pos.first() {
                Some(id) => json!({ "id": id }),
                None => json!({}),
            };
            match call(env, "msg.confirm", params) {
                Ok(result) => {
                    let held = result
                        .get("hold")
                        .and_then(|hold| hold.get("reason"))
                        .and_then(Value::as_str)
                        .map(|reason| format!(": held by project policy: {reason}"))
                        .unwrap_or_default();
                    let mid = result
                        .get("message")
                        .and_then(|m| m.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let delivery = result
                        .get("delivery")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    out(json, &result, format!("released {mid} ({delivery}){held}"))
                }
                Err(error) => fail(&error),
            }
        }
        "close" => {
            let params = match pos.first() {
                Some(task) => json!({ "task": task }),
                None => json!({}),
            };
            match call(env, "msg.close", params) {
                Ok(result) => {
                    let task = result.get("task").and_then(Value::as_str).unwrap_or_default();
                    out(json, &result, format!("closed {task}"))
                }
                Err(error) => fail(&error),
            }
        }
        "policy" => {
            if let Some(repo) = str("project") {
                if parsed.has("check")
                    || parsed.has("task")
                    || parsed.has("from")
                    || parsed.has("to")
                    || !pos.is_empty()
                    || (parsed.has("remove") && parsed.has("set-file"))
                {
                    return CmdResult::fail(2, "usage: pacer msg policy --project <repo-path> [--set-file rules.json --expect-rev N | --remove --expect-rev N]");
                }
                if parsed.has("remove") || str("set-file").is_some() {
                    let rev = str("expect-rev").and_then(|v| v.parse::<u64>().ok());
                    let Some(rev) = rev else {
                        return CmdResult::fail(2, "--expect-rev must be a nonnegative integer");
                    };
                    let policy = match str("set-file") {
                        Some(path) => match std::fs::read_to_string(path) {
                            Ok(text) => serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
                            Err(error) => return CmdResult::fail(2, format!("pacer: could not read {}: {error}", path)),
                        },
                        None => Value::Null,
                    };
                    let mut body = json!({ "repo": repo, "expect_rev": rev });
                    // `src/commands/msg.ts:88-89`: an array becomes `{rules: …}`;
                    // an object is spread onto the params as-is.
                    match policy {
                        Value::Object(map) => {
                            for (key, value) in map {
                                body[key] = value;
                            }
                        }
                        Value::Array(array) => {
                            body["rules"] = serde_json::Value::Array(array);
                        }
                        _ => {}
                    }
                    let op = if parsed.has("remove") {
                        "project.messaging.remove"
                    } else {
                        "project.messaging.set"
                    };
                    return match call(env, op, body) {
                        Ok(result) => out(json, &result, pretty_indent(&result, 2)),
                        Err(error) => fail(&error),
                    };
                }
                if str("expect-rev").is_some() {
                    return CmdResult::fail(2, "--expect-rev requires --set-file or --remove");
                }
                return match call(env, "project.messaging.get", json!({ "repo": repo })) {
                    Ok(result) => out(json, &result, pretty_indent(&result, 2)),
                    Err(error) => fail(&error),
                };
            }
            let check = if parsed.has("check") {
                let mut c = serde_json::Map::new();
                if let Some(from) = str("from") {
                    c.insert("from".into(), json!(from));
                }
                if let Some(to) = str("to") {
                    c.insert("to".into(), json!(target(to)));
                }
                c.insert("kind".into(), json!(str("kind").unwrap_or("message")));
                Value::Object(c)
            } else {
                Value::Null
            };
            let mut params = json!({});
            if let Some(task) = str("task") {
                params["task"] = json!(task);
            }
            if let Value::Object(_) = &check {
                params["check"] = check;
            }
            match call(env, "msg.policy", params) {
                Ok(result) => out(json, &result, pretty_indent(&result, 2)),
                Err(error) => fail(&error),
            }
        }
        _ => CmdResult::fail(2, MSG_USAGE),
    }
}

/// `msg hook` (`src/commands/msg.ts:42-50`). The session/stop/prompt hooks
/// render the messaging engine's decision and are fail-open: they must never
/// make a planner tool fail. The decision logic (stop-block policy, pending
/// messages, session status) is evaluated by the engine in the hooks
/// sub-area; for a run without such a decision the hook emits nothing.
fn msg_hook(args: &[String], _env: &Env) -> CmdResult {
    if args.len() != 3
        || !matches!(args[0].as_str(), "session" | "stop" | "prompt")
        || args[1] != "--planner"
        || !matches!(args[2].as_str(), "claude-code" | "codex")
    {
        return CmdResult::fail(2, HOOK_USAGE);
    }
    // Hooks never fail their caller: empty output means "no block".
    CmdResult { code: 0, out: String::new(), err: String::new(), keep_alive: false }
}

pub fn tree(args: &[String], env: &Env) -> CmdResult {
    let parsed = match command_args(args, &[], &["json"]) {
        Ok(parsed) => parsed,
        Err(message) => return CmdResult::fail(2, format!("pacer: {message}")),
    };
    if parsed.pos.len() != 1 {
        return CmdResult::fail(2, "usage: pacer tree <task> [--json]");
    }
    let task = &parsed.pos[0];
    match call(env, "tree.status", json!({ "task": task })) {
        Ok(result) => {
            if parsed.has("json") {
                return CmdResult::ok(pretty_indent(&result, 2));
            }
            let lines = result
                .get("nodes")
                .and_then(Value::as_array)
                .map(|nodes| {
                    nodes
                        .iter()
                        .map(|n| {
                            let id = n.get("id").and_then(Value::as_str).unwrap_or_default();
                            let state = n.get("state").and_then(Value::as_str).unwrap_or_default();
                            let closed = n.get("closed").and_then(Value::as_bool).unwrap_or(false);
                            let pending = n.get("pending").and_then(Value::as_u64).unwrap_or(0);
                            if closed {
                                format!("{id}  {state} (closed)  pending {pending}")
                            } else {
                                format!("{id}  {state}  pending {pending}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            CmdResult::ok(lines)
        }
        Err(error) => fail(&error),
    }
}

fn parse_f64(value: &str) -> Option<f64> {
    value.parse::<f64>().ok()
}