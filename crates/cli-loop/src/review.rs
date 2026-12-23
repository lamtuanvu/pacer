//! The review verbs: `review`, `task request-review`, `dismiss`, `answer`, `send`. Each calls
//! the operation the TypeScript command computed in process (`task.review`,
//! `task.request_review`, `task.dismiss`, `task.answer` or `question.answer`, `task.send`) and
//! prints what the TypeScript CLI printed: the confirmation line, or the operation result as
//! `JSON.stringify` spelled it.
//!
//! `answer` and `send` are carried out by the service (it holds the executor and the session); with
//! none running, the operation answers a bridge or front-door refusal in process and the command
//! says `service_not_running`. `review` is carried out in process when no service runs (the
//! CLI's in-process client is its front door, as in the TypeScript CLI); only a verdict that needs
//! a policy plugin or another runner's host says `service_not_running`.
use crate::common::{service_hint, stringify, text};
use crate::lifecycle::{gate, needs_front_door, not_running};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag, Kind as FlagKind},
};
use pacer_cli_kit::caller_policy;
use pacer_foundation::api::Code;
use serde_json::{Map, Value, json};
use std::io::IsTerminal;

const JSON_HELP: &str = "print the JSON the operation returned";
/// The largest `expect_rev` the schema takes.
const MAX_REV: i64 = 9_007_199_254_740_991;

/// `EXECUTOR_DELEGATE_ERROR`: the text an executor gets for `--send-back` and `--retry-on`.
const EXECUTOR_DELEGATE: &str = "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.";

const fn rev_flag() -> Flag {
    Flag {
        kind: FlagKind::Int {
            min: 1,
            max: MAX_REV,
        },
        ..Flag::valued(
            "expect-rev",
            "<n>",
            "refuse when the task changed since this revision",
        )
    }
}

pub const REVIEW_ARGS: &[Arg] = &[Arg::required("task-id", "the task")];
pub const REVIEW_FLAGS: &[Flag] = &[
    Flag::boolean("accept", "accept the result"),
    Flag::boolean("reject", "reject the result"),
    Flag::boolean("send-back", "continue the task with the note as feedback"),
    Flag::valued("retry-on", "<executor>", "retry on another executor"),
    Flag::valued("note", "<text>", "the reviewer's note"),
    Flag::valued("kind", "<k>", "the task kind, when the review changes it"),
    Flag::boolean("json", JSON_HELP),
];
pub const REQUEST_ARGS: &[Arg] = &[Arg::required("task-id", "the task")];
pub const REQUEST_FLAGS: &[Flag] = &[
    Flag::valued("note", "<text>", "why a person should decide"),
    rev_flag(),
    Flag::boolean("json", JSON_HELP),
];
pub const DISMISS_ARGS: &[Arg] = &[Arg {
    variadic: true,
    ..Arg::required("task-id", "a settled task")
}];
pub const DISMISS_FLAGS: &[Flag] = &[Flag::boolean("json", JSON_HELP)];
pub const ANSWER_ARGS: &[Arg] = &[
    Arg::required("target", "a task, or a question (q_...)"),
    Arg::required("text", "the answer"),
];
pub const ANSWER_FLAGS: &[Flag] = &[
    Flag::valued("note", "<text>", "a note kept with a question's answer"),
    rev_flag(),
    Flag::boolean("json", JSON_HELP),
];
pub const SEND_ARGS: &[Arg] = &[
    Arg::required("task-id", "the interactive lane"),
    Arg::required("message", "what to type into its terminal"),
];
pub const SEND_FLAGS: &[Flag] = &[
    Flag::boolean("force", "take the driving lease from another client"),
    Flag::boolean("json", JSON_HELP),
];

/// What a command that needs the service says in process, as the operation worded it.
fn needs_service(error: &CliError) -> bool {
    needs_front_door(error)
        || (error.code == Code::Unavailable && error.message.contains("bridge unavailable"))
}

fn map(what: &'static str) -> impl Fn(CliError) -> CliError {
    move |e| {
        if needs_service(&e) {
            not_running(what)
        } else {
            service_hint(e)
        }
    }
}

fn task_id(inv: &Invocation<'_>) -> String {
    inv.args.pos(0).unwrap_or_default().to_owned()
}

fn print_result(inv: &mut Invocation<'_>, result: &Value, text_out: &str, indent: Option<usize>) {
    if inv.args.has("json") {
        inv.io.line(&stringify(result, indent));
    } else {
        inv.io.line(text_out);
    }
}

/// An orchestrator turn, by role or by run grant: it never delegates.
fn orchestrating(inv: &Invocation<'_>) -> bool {
    inv.env.orchestrator()
}

pub fn review(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = task_id(inv);
    let retry_on = inv.args.flag("retry-on").filter(|e| !e.is_empty());
    let chosen = [
        inv.args.has("accept"),
        inv.args.has("reject"),
        inv.args.has("send-back"),
        retry_on.is_some(),
    ];
    if chosen.iter().filter(|c| **c).count() != 1 {
        return Err(CliError::invalid(
            "give exactly one of --accept, --reject, --send-back or --retry-on <executor>",
        ));
    }
    let cwd = std::env::current_dir().ok();
    let delegating = inv.args.has("send-back") || retry_on.is_some();
    if retry_on.is_some() && orchestrating(inv) {
        return Err(CliError::new(
            Code::NotAllowed,
            "pacer: orchestrator cannot delegate via --retry-on",
        ));
    }
    if delegating
        && cwd
            .as_deref()
            .is_some_and(|dir| caller_policy::executor_session(inv.env, dir))
    {
        return Err(CliError::new(Code::NotAllowed, EXECUTOR_DELEGATE));
    }
    let verdict = if inv.args.has("accept") {
        "accept"
    } else if inv.args.has("reject") {
        "reject"
    } else if inv.args.has("send-back") {
        "send_back"
    } else {
        "retry"
    };
    let mut params = Map::new();
    params.insert("id".into(), json!(id));
    params.insert("verdict".into(), json!(verdict));
    if let Some(executor) = retry_on {
        params.insert("executor".into(), json!(executor));
    }
    for key in ["kind", "note"] {
        if let Some(value) = inv.args.flag(key) {
            params.insert(key.into(), json!(value));
        }
    }
    gate(inv, "task.review", &params)?;
    // The person at a terminal decides as the human (`participant: localHuman`): a `review: person`
    // step takes no other verdict, and the send-back feedback message keeps `from: human`.
    let human = local_human_here(inv);
    let client = inv
        .client_for("task.review")
        .map_err(map("reviewing a task"))?;
    let called = if human {
        client.call_as_human("task.review", Value::Object(params))
    } else {
        client.call("task.review", Value::Object(params))
    };
    let result = called.map_err(map("reviewing a task"))?;
    let conflict = result["merge"] == "conflict";
    let line = if conflict {
        format!("{id} merge conflict  {}", text(&result["resolution_task"]))
            .trim_end()
            .to_owned()
    } else {
        format!("{id} reviewed")
    };
    print_result(inv, &result, &line, None);
    Ok(i32::from(conflict))
}

/// Whether the person at a terminal runs this command (`localHuman`).
pub(crate) fn local_human_here(inv: &Invocation<'_>) -> bool {
    let cwd = std::env::current_dir().unwrap_or_default();
    caller_policy::local_human(inv.env, &cwd, std::io::stdin().is_terminal())
}

pub fn request_review(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = task_id(inv);
    let mut params = Map::new();
    params.insert("id".into(), json!(id));
    if let Some(note) = inv.args.flag("note") {
        params.insert("note".into(), json!(note));
    }
    if let Some(rev) = inv
        .args
        .flag("expect-rev")
        .and_then(|r| r.parse::<i64>().ok())
    {
        params.insert("expect_rev".into(), json!(rev));
    }
    gate(inv, "task.request_review", &params)?;
    let result = inv
        .call("task.request_review", Value::Object(params))
        .map_err(service_hint)?;
    print_result(inv, &result, &format!("{id} review requested"), None);
    Ok(0)
}

pub fn dismiss(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let ids: Vec<String> = inv.args.positionals.clone();
    let mut params = Map::new();
    params.insert("ids".into(), json!(ids));
    gate(inv, "task.dismiss", &params)?;
    let result = inv
        .call("task.dismiss", Value::Object(params))
        .map_err(service_hint)?;
    // The TypeScript command printed the same lines with or without `--json`.
    let lines: Vec<String> = result["dismissed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|id| format!("{} dismissed", text(id)))
        .collect();
    if !lines.is_empty() {
        inv.io.line(&lines.join("\n"));
    }
    let unknown: Vec<&Value> = result["unknown"].as_array().into_iter().flatten().collect();
    for id in &unknown {
        inv.io
            .error_line(&format!("pacer: unknown task {}", text(id)));
    }
    Ok(if unknown.is_empty() { 0 } else { 2 })
}

pub fn answer(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let target = task_id(inv);
    let answer = inv.args.pos(1).unwrap_or_default().to_owned();
    let result = if target.starts_with("q_") {
        let question = json!({"id": target});
        let current = inv.call("question.get", question).map_err(service_hint)?;
        let expect_rev = inv
            .args
            .flag("expect-rev")
            .and_then(|r| r.parse::<i64>().ok())
            .map_or_else(|| current["rev"].clone(), |rev| json!(rev));
        let mut params = Map::new();
        params.insert("id".into(), json!(target));
        params.insert("answer".into(), json!(answer));
        if let Some(note) = inv.args.flag("note") {
            params.insert("note".into(), json!(note));
        }
        params.insert("expect_rev".into(), expect_rev);
        gate(inv, "question.answer", &params)?;
        inv.call("question.answer", Value::Object(params))
            .map_err(service_hint)?
    } else {
        answer_task(inv, &target, &answer).map_err(map("answering a task"))?
    };
    // The answer is always the JSON; `--json` only indents it.
    let indent = inv.args.has("json").then_some(2);
    inv.io.line(&stringify(&result, indent));
    Ok(0)
}

/// How often an answer is sent again because the task changed while its question stayed open.
const ANSWER_TRIES: usize = 3;

/// `task.answer` for the question the task shows, by the revision it was read at (`--expect-rev`, or as it
/// is now), so an answer sent twice at once is given once. Another write that leaves the question open does
/// not refuse the person; words this run was just told do not answer its next question unasked.
fn answer_task(inv: &mut Invocation<'_>, id: &str, answer: &str) -> Result<Value, CliError> {
    let mut params = Map::new();
    params.insert("id".into(), json!(id));
    params.insert("text".into(), json!(answer));
    let named = inv
        .args
        .flag("expect-rev")
        .and_then(|r| r.parse::<i64>().ok());
    if let Some(rev) = named {
        params.insert("expect_rev".into(), json!(rev));
    }
    gate(inv, "task.answer", &params)?;
    // The person at a terminal answers as `human`, so a forward keeps `from: human`.
    let human = local_human_here(inv);
    let client = inv.client_for("task.answer")?;
    // A caller that may answer but not read the task sends what it has.
    let read = || client.call("task.get", json!({"id": id})).ok();
    let shown = if named.is_some() { None } else { read() };
    if let Some(task) = &shown
        && task["question"]["lastAnswer"] == answer
    {
        return Err(CliError::new(
            Code::Conflict,
            format!(
                "\u{201c}{answer}\u{201d} was just given to another question. The task now asks: {}",
                text(&task["question"]["text"])
            ),
        )
        .hint(format!(
            "To give the same answer again: pacer answer {id} --expect-rev {} -- <answer>",
            task["rev"]
        )));
    }
    answer_shown(shown, read, |rev| {
        if let Some(rev) = rev {
            params.insert("expect_rev".into(), rev.clone());
        }
        let sent = Value::Object(params.clone());
        if human {
            client.call_as_human("task.answer", sent)
        } else {
            client.call("task.answer", sent)
        }
    })
}

/// Sends the answer by the revision of `shown`, and again while only the revision moved.
fn answer_shown(
    mut shown: Option<Value>,
    read: impl Fn() -> Option<Value>,
    mut send: impl FnMut(Option<&Value>) -> Result<Value, CliError>,
) -> Result<Value, CliError> {
    let question = |t: &Value| (t["question"]["text"].clone(), t["question"]["at"].clone());
    let mut left = ANSWER_TRIES;
    loop {
        left -= 1;
        let error = match send(shown.as_ref().map(|t| &t["rev"])) {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        // Refused for the revision, before anything was saved or sent.
        let stale =
            error.message == "task changed" || error.message.starts_with("Work revision changed");
        let was = shown.take().filter(|_| stale && left > 0);
        shown = was.and_then(|was| {
            read().filter(|now| {
                now["rev"] != was["rev"]
                    && question(now) == question(&was)
                    && now["question"]["answer"].is_null()
            })
        });
        if shown.is_none() {
            return Err(error);
        }
    }
}

pub fn send(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = task_id(inv);
    let mut params = Map::new();
    params.insert("id".into(), json!(id));
    params.insert("text".into(), json!(inv.args.pos(1).unwrap_or_default()));
    params.insert("force".into(), json!(inv.args.has("force")));
    gate(inv, "task.send", &params)?;
    let result = inv
        .call("task.send", Value::Object(params))
        .map_err(map("sending a message"))?;
    print_result(inv, &result, &format!("sent to {id}"), None);
    Ok(0)
}

#[cfg(test)]
#[path = "review_tests.rs"]
mod tests;
