//! Native `msg` and `tree` front-doors (`src/commands/msg.ts`). The router
//! sends every `msg` and `tree` form here; message ops run through the connected
//! client (HTTP to a service, in-process to the local home's API).

use super::{connect, Env};
use crate::{args::command_args, client::ConnectOpts, output::CmdResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

const MSG_USAGE: &str = "usage: pacer msg send|inbox|log|read|confirm|close|policy|hook";
const SEND_USAGE: &str = "usage: pacer msg send <task|participant> | --to <participant> \"<text>\" [--question] [--answer <id>] [--request-id <k>] [--wait] [--json]";
const TREE_USAGE: &str = "usage: pacer tree <task> [--json]";
const POLICY_PROJECT_USAGE: &str =
    "usage: pacer msg policy --project <repo-path> [--set-file rules.json --expect-rev N | --remove --expect-rev N]";

const VALUE_FLAGS: &[&str] = &[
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
];
const BOOL_FLAGS: &[&str] = &["question", "wait", "json", "all", "check", "remove"];

/// Deliveries that never start a turn, so `--wait` must not block (`src/commands/msg.ts:16-22`).
static NO_REPLY: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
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
    ])
});

fn is_task_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 22
        && &bytes[..2] == b"t-"
        && bytes[10] == b'-'
        && bytes[17] == b'-'
        && bytes[2..10].iter().all(u8::is_ascii_digit)
        && bytes[11..17].iter().all(u8::is_ascii_digit)
        && bytes[18..].iter().all(u8::is_ascii_hexdigit)
}

/// `target()` (`src/commands/msg.ts:15`): a task id becomes `task:<id>`.
pub fn target(s: &str) -> String {
    if is_task_id(s) {
        format!("task:{s}")
    } else {
        s.to_string()
    }
}

/// `show()` (`src/commands/msg.ts:31`): `(no messages)` when empty.
pub fn show(messages: &Value) -> String {
    let list = messages
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let (id, from, to, kind, body) = (
                        m.get("id")?.as_str()?,
                        m.get("from")?.as_str()?,
                        m.get("to")?.as_str()?,
                        m.get("kind")?.as_str()?,
                        m.get("body")?.as_str()?,
                    );
                    Some(format!("{id}  {kind}  {from} -> {to}\n{body}\n"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if list.is_empty() {
        "(no messages)".into()
    } else {
        list
    }
}

/// `fail()` (`src/commands/msg.ts:33-37`): include `data.reason` and hint.
fn explain_msg(error: &crate::client::ApiError) -> String {
    let reason = error
        .reason
        .as_deref()
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default();
    let hint = error
        .hint
        .as_deref()
        .map(|hint| format!("\n{hint}"))
        .unwrap_or_default();
    format!("pacer: {}{reason}{hint}", error.message)
}

fn call(env: &Env, op: &str, params: Value) -> Result<Value, String> {
    // `msg.wait` holds the HTTP response for `timeout_s`. The default 15s
    // socket timeout would surface as EAGAIN before the service answers.
    let timeout_ms = (op == "msg.wait").then(|| {
        params
            .get("timeout_s")
            .and_then(Value::as_u64)
            .unwrap_or(600)
            .saturating_mul(1000)
            .saturating_add(5_000)
    });
    let client = connect(
        env,
        ConnectOpts {
            timeout_ms,
            ..ConnectOpts::default()
        },
    )
    .map_err(|e| explain_msg(&e))?;
    client.call(op, params).map_err(|e| explain_msg(&e))
}

fn pretty(v: &Value) -> String {
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut buf, formatter);
    let _ = serde::Serialize::serialize(v, &mut serializer);
    String::from_utf8(buf).unwrap_or_default()
}

fn messages_of(v: &Value) -> &Value {
    v.get("messages").unwrap_or(&Value::Null)
}

fn out(json: bool, value: &Value, text: String) -> CmdResult {
    CmdResult::ok(if json { pretty(value) } else { text })
}

/// `msgCmd` (`src/commands/msg.ts:39-103`).
pub fn msg(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let Some((sub, rest)) = args.split_first() else {
        return CmdResult::fail(2, MSG_USAGE.to_string());
    };
    if sub == "hook" {
        return super::hooks::msg_hook(args, env, stdin);
    }
    let parsed = match command_args(rest, VALUE_FLAGS, BOOL_FLAGS) {
        Ok(p) => p,
        Err(message) => return CmdResult::fail(2, format!("pacer: {message}")),
    };
    let json = parsed.has("json");
    let opt = |k: &str| parsed.str(k).map(String::from);
    match sub.as_str() {
        "send" => {
            // `if (f("to") && pos.length === 1) pos.unshift(f("to"))`.
            let mut pos = parsed.pos.clone();
            if parsed.has("to") && pos.len() == 1 && let Some(to) = parsed.str("to") {
                pos.insert(0, to.to_string());
            }
            if pos.len() != 2 {
                return CmdResult::fail(2, SEND_USAGE.to_string());
            }
            let mut params = serde_json::Map::new();
            params.insert("to".into(), json!(target(&pos[0])));
            params.insert("body".into(), json!(pos[1]));
            let kind = if opt("answer").is_some() {
                "answer"
            } else if parsed.has("question") {
                "question"
            } else {
                "message"
            };
            params.insert("kind".into(), json!(kind));
            if let Some(answer) = opt("answer") {
                params.insert("reply_to".into(), json!(answer));
            }
            if let Some(req) = opt("request-id") {
                params.insert("request_id".into(), json!(req));
            }
            let r = match call(env, "msg.send", Value::Object(params)) {
                Ok(r) => r,
                Err(e) => return CmdResult::fail(2, e),
            };
            let id = r
                .get("message")
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let delivery = r.get("delivery").and_then(Value::as_str).unwrap_or_default();
            let held = r
                .get("hold")
                .and_then(|h| h.get("reason"))
                .and_then(Value::as_str)
                .map(|reason| {
                    format!("held by project policy: {reason}; the message stays pending")
                });
            if !parsed.has("wait") {
                let text = match &held {
                    Some(why) => format!("sent {id} ({delivery}): {why}"),
                    None => format!("sent {id} ({delivery})"),
                };
                return out(json, &r, text);
            }
            // No turn will run for these, so no reply is coming.
            let why = held
                .or_else(|| NO_REPLY.get(delivery).map(|s| (*s).to_string()));
            if let Some(why) = why {
                let payload = json!({
                    "sent": r,
                    "reply": null,
                    "reason": format!("{delivery}: {why}"),
                });
                return out(
                    json,
                    &payload,
                    format!("sent {id} ({delivery}); not waiting: {why}"),
                );
            }
            let timeout_s = parsed
                .str("timeout")
                .and_then(|t| t.parse::<u64>().ok())
                .unwrap_or(600);
            let w = match call(
                env,
                "msg.wait",
                json!({ "reply_to": id, "timeout_s": timeout_s }),
            ) {
                Ok(w) => w,
                Err(e) => return CmdResult::fail(2, e),
            };
            let payload = json!({ "sent": r, "reply": w });
            out(json, &payload, show(messages_of(&w)))
        }
        "inbox" => {
            let (op, params) = if parsed.has("wait") {
                (
                    "msg.wait",
                    json!({
                        "timeout_s": parsed.str("timeout").and_then(|t| t.parse().ok()).unwrap_or(600)
                    }),
                )
            } else {
                ("msg.inbox", json!({ "unread_only": !parsed.has("all") }))
            };
            match call(env, op, params) {
                Ok(r) => {
                    let participant = r
                        .get("participant")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let text = format!("inbox for {participant}\n\n{}", show(messages_of(&r)));
                    out(json, &r, text)
                }
                Err(e) => CmdResult::fail(2, e),
            }
        }
        "log" => {
            let mut params = serde_json::Map::new();
            if let Some(task) = parsed.pos.first() {
                params.insert("task".into(), json!(task));
            }
            match call(env, "msg.log", Value::Object(params)) {
                Ok(r) => out(json, &r, show(messages_of(&r))),
                Err(e) => CmdResult::fail(2, e),
            }
        }
        "read" => {
            let params = json!({ "ids": parsed.pos.clone() });
            match call(env, "msg.read", params) {
                Ok(r) => out(
                    json,
                    &r,
                    format!(
                        "marked {} read",
                        r.get("read").and_then(Value::as_u64).unwrap_or(0)
                    ),
                ),
                Err(e) => CmdResult::fail(2, e),
            }
        }
        "confirm" => {
            let mut params = serde_json::Map::new();
            if let Some(id) = parsed.pos.first() {
                params.insert("id".into(), json!(id));
            }
            match call(env, "msg.confirm", Value::Object(params)) {
                Ok(r) => {
                    let id = r
                        .get("message")
                        .and_then(|m| m.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let delivery = r.get("delivery").and_then(Value::as_str).unwrap_or_default();
                    let hold = r
                        .get("hold")
                        .and_then(|h| h.get("reason"))
                        .and_then(Value::as_str)
                        .map(|reason| format!(": held by project policy: {reason}"))
                        .unwrap_or_default();
                    out(json, &r, format!("released {id} ({delivery}){hold}"))
                }
                Err(e) => CmdResult::fail(2, e),
            }
        }
        "close" => {
            let mut params = serde_json::Map::new();
            if let Some(task) = parsed.pos.first() {
                params.insert("task".into(), json!(task));
            }
            match call(env, "msg.close", Value::Object(params)) {
                Ok(r) => out(
                    json,
                    &r,
                    format!(
                        "closed {}",
                        r.get("task").and_then(Value::as_str).unwrap_or_default()
                    ),
                ),
                Err(e) => CmdResult::fail(2, e),
            }
        }
        "policy" => {
            if let Some(repo) = opt("project") {
                if parsed.has("check")
                    || parsed.has("task")
                    || parsed.has("from")
                    || parsed.has("to")
                    || !parsed.pos.is_empty()
                    || (parsed.has("remove") && parsed.has("set-file"))
                {
                    return CmdResult::fail(2, POLICY_PROJECT_USAGE.to_string());
                }
                if parsed.has("remove") || parsed.has("set-file") {
                    let rev = match opt("expect-rev").and_then(|s| s.parse::<i64>().ok()) {
                        Some(rev) if rev >= 0 => rev,
                        _ => {
                            return CmdResult::fail(
                                2,
                                "--expect-rev must be a nonnegative integer".to_string(),
                            );
                        }
                    };
                    let mut params = serde_json::Map::new();
                    params.insert("repo".into(), json!(repo));
                    params.insert("expect_rev".into(), json!(rev));
                    let op = if parsed.has("remove") {
                        "project.messaging.remove"
                    } else {
                        let path = match opt("set-file") {
                            Some(p) => p,
                            None => {
                                return CmdResult::fail(2, POLICY_PROJECT_USAGE.to_string());
                            }
                        };
                        let text = match std::fs::read_to_string(&path) {
                            Ok(t) => t,
                            Err(e) => return CmdResult::fail(2, format!("pacer: {e}")),
                        };
                        let value: Value = match serde_json::from_str(&text) {
                            Ok(v) => v,
                            Err(e) => return CmdResult::fail(2, format!("pacer: {e}")),
                        };
                        if let Some(obj) = value.as_object() {
                            for (k, v) in obj {
                                params.insert(k.clone(), v.clone());
                            }
                        } else if value.is_array() {
                            params.insert("rules".into(), value);
                        } else {
                            return CmdResult::fail(2, "pacer: set-file must be JSON".to_string());
                        }
                        "project.messaging.set"
                    };
                    return match call(env, op, Value::Object(params)) {
                        Ok(r) => out(json, &r, pretty(&r)),
                        Err(e) => CmdResult::fail(2, e),
                    };
                }
                if parsed.has("expect-rev") {
                    return CmdResult::fail(
                        2,
                        "--expect-rev requires --set-file or --remove".to_string(),
                    );
                }
                return match call(env, "project.messaging.get", json!({ "repo": repo })) {
                    Ok(r) => out(json, &r, pretty(&r)),
                    Err(e) => CmdResult::fail(2, e),
                };
            }
            let mut params = serde_json::Map::new();
            if let Some(task) = opt("task") {
                params.insert("task".into(), json!(task));
            }
            if parsed.has("check") {
                let mut check = serde_json::Map::new();
                if let Some(from) = opt("from") {
                    check.insert("from".into(), json!(from));
                }
                if let Some(to) = opt("to") {
                    check.insert("to".into(), json!(target(&to)));
                }
                check.insert(
                    "kind".into(),
                    json!(opt("kind").unwrap_or_else(|| "message".into())),
                );
                params.insert("check".into(), json!(check));
            }
            match call(env, "msg.policy", Value::Object(params)) {
                Ok(r) => out(json, &r, pretty(&r)),
                Err(e) => CmdResult::fail(2, e),
            }
        }
        _ => CmdResult::fail(2, MSG_USAGE.to_string()),
    }
}

/// `treeCmd` (`src/commands/msg.ts:105-112`).
pub fn tree(args: &[String], env: &Env) -> CmdResult {
    let parsed = match command_args(args, &[], &["json"]) {
        Ok(p) => p,
        Err(message) => return CmdResult::fail(2, format!("pacer: {message}")),
    };
    if parsed.pos.len() != 1 {
        return CmdResult::fail(2, TREE_USAGE.to_string());
    }
    let task = parsed.pos[0].clone();
    match call(env, "tree.status", json!({ "task": task })) {
        Ok(r) => {
            let nodes = r
                .get("nodes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|n| {
                            let id = n.get("id")?.as_str()?;
                            let state = n.get("state")?.as_str()?;
                            let closed = n.get("closed").and_then(Value::as_bool) == Some(true);
                            let pending = n.get("pending").and_then(Value::as_u64).unwrap_or(0);
                            Some(format!(
                                "{id}  {state}{}  pending {pending}",
                                if closed { " (closed)" } else { "" }
                            ))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            CmdResult::ok(if parsed.has("json") {
                pretty(&r)
            } else {
                nodes
            })
        }
        Err(e) => CmdResult::fail(2, e),
    }
}
