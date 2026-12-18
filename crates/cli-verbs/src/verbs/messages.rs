//! Caller-local message verbs (`commands/msg.ts`): identity comes from this CLI.
use super::watch::terminal_json;
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::{Ctx, ctx::unix_now};
use serde_json::{Value, json};

pub const ARGS: &[Arg] = &[Arg {
    variadic: true,
    ..Arg::optional("args", "message command and arguments")
}];
pub const FLAGS: &[Flag] = &[
    Flag::valued("answer", "<id>", "reply to question"),
    Flag::valued("request-id", "<id>", "idempotency key"),
    Flag::valued("task", "<id>", "task"),
    Flag::valued("from", "<participant>", "sender"),
    Flag::valued("to", "<participant>", "recipient"),
    Flag::valued("kind", "<kind>", "kind"),
    Flag::valued("timeout", "<seconds>", "wait timeout"),
    Flag::valued("project", "<path>", "project policy"),
    Flag::path("set-file", "<path>", "policy JSON"),
    Flag::valued("expect-rev", "<n>", "policy revision"),
    Flag::boolean("question", "send a question"),
    Flag::boolean("wait", "wait for messages"),
    Flag::boolean("json", "print JSON"),
    Flag::boolean("all", "include read messages"),
    Flag::boolean("check", "check policy"),
    Flag::boolean("remove", "remove policy"),
];
pub const TREE_FLAGS: &[Flag] = &[Flag::boolean("json", "print JSON")];
pub const TREE_ARGS: &[Arg] = &[Arg::required("task", "task id")];
fn target(id: &str) -> String {
    if task_id(id) {
        format!("task:{id}")
    } else {
        id.into()
    }
}
fn call(inv: &mut Invocation<'_>, op: &str, params: Value) -> Result<Value, CliError> {
    let mut ctx = Ctx::with(
        inv.env.home.clone(),
        inv.env.pacer_home.clone(),
        inv.env.vars.clone(),
        unix_now(),
    );
    // Use the same full role/cwd detection as the caller policy, even with the core off.
    // This precedes planner identity: an unmarked task lane cannot become its planner.
    let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
    let executor = crate::caller_policy::executor_session(inv.env, &cwd);
    if executor {
        ctx.env.insert("PACER_ROLE".into(), "executor".into());
    }
    // localHuman (participants.ts): a terminal alone does not establish a person.
    // Strip inherited transport assertions; only this local predicate can add one.
    use std::io::IsTerminal;
    let human = std::io::stdin().is_terminal()
        && !executor
        && !inv.env.orchestrator()
        && ![
            "AI_AGENT",
            "OPENCODE",
            "CURSOR_AGENT",
            "PACER_PLANNER_SESSION",
            "CODEX_THREAD_ID",
            "CODEX_SANDBOX",
        ]
        .iter()
        .any(|key| ctx.env.get(*key).is_some_and(|v| !v.is_empty()))
        && ctx.env.get("CLAUDECODE").is_none_or(|v| v != "1");
    let ctx = pacer_messaging_ops::msg_ops::with_http_caller(ctx, false, human);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::invalid(e.to_string()))?;
    // A message to a task starts its turn, which policy plugins admit (API-5): with plugins
    // granted it goes to the service that runs them, or is refused. Nothing here runs them.
    if let Some(reply) = runtime.block_on(through_service(inv, &ctx, op, &params, human)) {
        return reply;
    }
    runtime
        .block_on(async {
            if pacer_messaging_ops::msg_writes::uses_bridge(op) {
                let mut bridge = pacer_message_turns::NativeBridge { ctx: ctx.clone() };
                pacer_messaging_ops::msg_writes::call(&ctx, op, params, &mut bridge).await
            } else {
                let registry = pacer_server::native::registry("");
                match registry.get(op) {
                    Some(entry) => (entry.call)(&ctx, params).await,
                    None => Err(registry.unknown_op(op, &[])),
                }
            }
        })
        .map_err(failed)
}
fn failed(error: pacer_foundation::api::CoreError) -> CliError {
    let reason = error
        .data
        .as_ref()
        .and_then(|v| v["reason"].as_str())
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    let mut out = CliError::from(error);
    out.message.push_str(&reason);
    out.exit = Some(2);
    out
}
/// The service's answer to a `msg.send` to a task while a policy plugin or a closed policy may
/// veto its turn; `None` when this process answers (no plugin granted, or another operation).
/// A planner session speaks for itself, a person goes through a local-human session, and with
/// no service the request is refused rather than admitted unasked.
async fn through_service(
    inv: &Invocation<'_>,
    ctx: &Ctx,
    op: &str,
    params: &Value,
    human: bool,
) -> Option<Result<Value, CliError>> {
    use pacer_server::native::{msg_ops, service_route};
    if op != "msg.send" || service_route::refuse_unasked(ctx, op, params).is_none() {
        return None;
    }
    if human {
        let client =
            pacer_cli_kit::client::connect(inv.env, op, pacer_cli_kit::client::Options::default());
        return Some(client.and_then(|client| client.call_as_human(op, params.clone())));
    }
    let planner = msg_ops::planner_of(ctx);
    service_route::through_service(ctx, op, params, "cli", planner.as_deref())
        .await
        .map(|reply| reply.map_err(failed))
}
fn show(value: &Value) -> String {
    let rows = value
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            format!(
                "{}  {}  {} -> {}\n{}\n",
                text(m, "id"),
                text(m, "kind"),
                text(m, "from"),
                text(m, "to"),
                crate::output::strip_controls(text(m, "body"))
            )
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        "(no messages)".into()
    } else {
        rows.join("\n")
    }
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn output(inv: &mut Invocation<'_>, value: Value, text: String) -> Result<i32, CliError> {
    inv.io.line(&if inv.args.has("json") {
        terminal_json(&value, true)
    } else {
        text
    });
    Ok(0)
}
/// Mirror commands/accounts.ts commandArgs, including single-dash positionals,
/// exact long options (no equals syntax or `--` delimiter), and duplicate rejection.
/// Invalid forms stay on the unmodified TS forwarding path.
pub fn waited_send(args: &[String]) -> Option<bool> {
    if args.first()?.as_str() != "send" {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut pos = 0;
    let mut to = false;
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        let Some(key) = arg.strip_prefix("--") else {
            pos += 1;
            continue;
        };
        FLAGS.iter().find(|flag| flag.name == key)?;
        if !seen.insert(key) {
            return None;
        }
        if !["question", "wait", "json", "all", "check", "remove"].contains(&key) {
            let value = rest.next()?;
            if value.is_empty() || value.starts_with("--") {
                return None;
            }
            to |= key == "to";
        }
    }
    (seen.contains("wait") && (pos == 2 || (to && pos == 1))).then(|| seen.contains("json"))
}

mod message_child;
pub use message_child::internal_wait;
/// The core still owns caller resolution and delivery in coexistence mode. Request
/// its structured command result so the front door can apply the wait exit contract
/// for both text and JSON callers. Inherited stdin preserves localHuman detection.
pub fn forward_wait(
    args: &[String],
    json: bool,
    env: &crate::env::CliEnv,
    io: &mut crate::output::Io,
) -> Result<i32, CliError> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().map_err(|e| CliError::invalid(e.to_string()))?;
    let core = crate::core_exec::resolve_core(&env.vars, &exe)
        .map_err(|e| CliError::invalid(e.to_string()))?;
    let Some((program, prefix)) = core.split_first() else {
        return Err(CliError::invalid("empty core argv"));
    };
    // Keep existing JSON flags intact: the core rejects duplicate options.
    let mut command = Command::new(program);
    command
        .args(prefix)
        .args(["msg", "send"])
        .args((!json).then_some("--json"))
        .args(&args[1..])
        .env_clear()
        .envs(crate::core_exec::child_env(&env.vars, &exe))
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit());
    let result = message_child::output(command)
        .map_err(|e| CliError::invalid(format!("could not run pacer-core: {e}")))?;
    let code = result.status.code().unwrap_or(1);
    if code != 0 {
        io.out.extend(result.stdout);
        return Ok(code);
    }
    let value: Value = serde_json::from_slice(&result.stdout)
        .map_err(|e| CliError::invalid(format!("invalid pacer-core message result: {e}")))?;
    if json {
        io.out.extend(result.stdout);
    } else if let Some(reason) = value["reason"].as_str() {
        // The core includes the delivery prefix in the structured reason.
        let reason = reason.split_once(": ").map_or(reason, |(_, reason)| reason);
        io.line(&format!(
            "sent {} ({}); not waiting: {reason}",
            text(&value["sent"]["message"], "id"),
            text(&value["sent"], "delivery")
        ));
    } else {
        io.line(&show(&value["reply"]["messages"]));
    }
    Ok(if value["reply"]["timedOut"] == true {
        2
    } else {
        0
    })
}
fn hold(reason: &str) -> String {
    if reason
        == "this task is a workflow planner, which takes no messages; only the person's answers to its own questions reach it"
    {
        reason.into()
    } else {
        format!("held by project policy: {reason}")
    }
}
fn timeout(inv: &Invocation<'_>) -> Result<f64, CliError> {
    inv.args
        .flag("timeout")
        .unwrap_or("600")
        .parse()
        .map_err(|_| CliError::invalid("Invalid timeout"))
}
pub fn msg(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let sub = inv.args.pos(0).unwrap_or("").to_owned();
    let pos = inv.args.positionals.get(1..).unwrap_or_default().to_vec();
    let f = |key| inv.args.flag(key).map(str::to_owned);
    match sub.as_str() {
        "send" => {
            let mut pos = pos;
            if let Some(to) = f("to")
                && pos.len() == 1
            {
                pos.insert(0, to);
            }
            if pos.len() != 2 {
                return Err(CliError::invalid(
                    "usage: pacer msg send <task|participant> | --to <participant> \"<text>\" [--question] [--answer <id>] [--request-id <k>] [--wait] [--json]",
                ));
            }
            let mut params = json!({"to":target(&pos[0]),"body":pos[1],"kind":if f("answer").is_some() {"answer"} else if inv.args.has("question") {"question"} else {"message"}});
            if let Some(id) = f("answer") {
                params["reply_to"] = json!(id);
            }
            if let Some(id) = f("request-id") {
                params["request_id"] = json!(id);
            }
            let sent = call(inv, "msg.send", params)?;
            let delivery = text(&sent, "delivery");
            let held = sent
                .get("hold")
                .filter(|h| !h.is_null())
                .map(|h| format!("{}; the message stays pending", hold(text(h, "reason"))));
            if !inv.args.has("wait") {
                let text = format!(
                    "sent {} ({delivery}){}",
                    text(&sent["message"], "id"),
                    held.map(|s| format!(": {s}")).unwrap_or_default()
                );
                return output(inv, sent, text);
            }
            let reason = held.or_else(|| match delivery {
                "no_session" => Some("the task has no session that a message turn can resume; the message stays pending".into()),
                "cap" => Some("the task tree reached its turn limit; the message stays pending".into()),
                "closed" => Some("the task is closed for messages".into()),
                "held" => Some("the message waits for human confirmation (pacer msg confirm)".into()),
                "live_unavailable" => Some("the conversation has ended; the message stays pending".into()), _ => None,
            });
            if let Some(reason) = reason {
                let text = format!(
                    "sent {} ({delivery}); not waiting: {reason}",
                    text(&sent["message"], "id")
                );
                return output(
                    inv,
                    json!({"sent":sent,"reply":null,"reason":format!("{delivery}: {reason}")}),
                    text,
                );
            }
            let reply = call(
                inv,
                "msg.wait",
                json!({"reply_to":sent["message"]["id"],"timeout_s":timeout(inv)?}),
            )?;
            let timed_out = reply["timedOut"] == true;
            let text = show(&reply["messages"]);
            output(inv, json!({"sent":sent,"reply":reply}), text)?;
            Ok(if timed_out { 2 } else { 0 })
        }
        "inbox" => {
            let params = if inv.args.has("wait") {
                json!({"timeout_s":timeout(inv)?})
            } else {
                json!({"unread_only":!inv.args.has("all")})
            };
            let result = call(
                inv,
                if inv.args.has("wait") {
                    "msg.wait"
                } else {
                    "msg.inbox"
                },
                params,
            )?;
            let text = format!(
                "inbox for {}\n\n{}",
                text(&result, "participant"),
                show(&result["messages"])
            );
            output(inv, result, text)
        }
        "log" => {
            let mut p = json!({});
            if let Some(id) = pos.first() {
                p["task"] = json!(id);
            }
            let r = call(inv, "msg.log", p)?;
            let t = show(&r["messages"]);
            output(inv, r, t)
        }
        "read" => {
            let r = call(inv, "msg.read", json!({"ids":pos}))?;
            let t = format!("marked {} read", r["read"]);
            output(inv, r, t)
        }
        "confirm" => {
            let r = call(inv, "msg.confirm", json!({"id":pos.first()}))?;
            let t = format!(
                "released {} ({}){}",
                text(&r["message"], "id"),
                text(&r, "delivery"),
                r.get("hold")
                    .filter(|v| !v.is_null())
                    .map(|v| format!(": {}", hold(text(v, "reason"))))
                    .unwrap_or_default()
            );
            output(inv, r, t)
        }
        "close" => {
            let r = call(inv, "msg.close", json!({"task":pos.first()}))?;
            let t = format!("closed {}", text(&r, "task"));
            output(inv, r, t)
        }
        "policy" => {
            let mut p = json!({});
            let op = if let Some(repo) = f("project") {
                if inv.args.has("check")
                    || inv.args.has("task")
                    || inv.args.has("from")
                    || inv.args.has("to")
                    || !pos.is_empty()
                    || (inv.args.has("remove") && inv.args.has("set-file"))
                {
                    return Err(CliError::invalid(
                        "usage: pacer msg policy --project <repo-path> [--set-file rules.json --expect-rev N | --remove --expect-rev N]",
                    ));
                }
                p["repo"] = json!(repo);
                if inv.args.has("remove") || inv.args.has("set-file") {
                    let rev = f("expect-rev")
                        .and_then(|v| v.parse::<u64>().ok())
                        .filter(|n| *n <= 9_007_199_254_740_991)
                        .ok_or_else(|| {
                            CliError::invalid("--expect-rev must be a nonnegative integer")
                        })?;
                    p["expect_rev"] = json!(rev);
                    if let Some(file) = f("set-file") {
                        let value: Value = serde_json::from_slice(
                            &std::fs::read(file).map_err(|e| CliError::invalid(e.to_string()))?,
                        )
                        .map_err(|e| CliError::invalid(e.to_string()))?;
                        if value.is_array() {
                            p["rules"] = value;
                        } else if let Some(map) = value.as_object() {
                            for (k, v) in map {
                                p[k] = v.clone();
                            }
                        }
                    }
                    if inv.args.has("remove") {
                        "project.messaging.remove"
                    } else {
                        "project.messaging.set"
                    }
                } else {
                    if inv.args.has("expect-rev") {
                        return Err(CliError::invalid(
                            "--expect-rev requires --set-file or --remove",
                        ));
                    }
                    "project.messaging.get"
                }
            } else {
                if let Some(task) = f("task") {
                    p["task"] = json!(task);
                }
                if inv.args.has("check") {
                    p["check"] = json!({"kind":f("kind").unwrap_or("message".into())});
                    if let Some(from) = f("from") {
                        p["check"]["from"] = json!(from);
                    }
                    if let Some(to) = f("to") {
                        p["check"]["to"] = json!(target(&to));
                    }
                }
                "msg.policy"
            };
            let r = call(inv, op, p)?;
            let t = serde_json::to_string_pretty(&r).unwrap_or_default();
            output(inv, r, t)
        }
        _ => Err(CliError::invalid(
            "usage: pacer msg send|inbox|log|read|confirm|close|policy|hook",
        )),
    }
}
pub fn tree(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let r = call(inv, "tree.status", json!({"task":inv.args.pos(0)}))?;
    let t = r["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| {
            format!(
                "{}  {}{}  pending {}",
                text(n, "id"),
                text(n, "state"),
                if n["closed"] == true { " (closed)" } else { "" },
                n["pending"]
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    output(inv, r, t)
}

fn task_id(id: &str) -> bool {
    let parts: Vec<_> = id.split('-').collect();
    matches!(parts.as_slice(), ["t", date, time, hash] if date.len()==8 && time.len()==6 && hash.len()==4 && date.bytes().chain(time.bytes()).all(|b|b.is_ascii_digit()) && hash.bytes().all(|b|b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}
