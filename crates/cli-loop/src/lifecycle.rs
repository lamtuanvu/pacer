//! The lifecycle verbs: `delegate`, `wait`, `stop` and `retry`. Each calls the operation the
//! TypeScript command computed in process (`task.delegate`, `task.wait`, `task.stop`,
//! `task.retry`), prints the operation result for `--json` and renders the TypeScript text
//! otherwise.
//!
//! The wait verbs need the service: it is the one that runs the task. With none running,
//! `delegate --wait` fails at once with `service_not_running`, before it creates a task (D11).
use crate::common::{pretty, service_hint, text};
use crate::tasks::render_task;
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag, Kind as FlagKind},
};
use pacer_cli_kit::{
    caller_policy,
    client::{Kind, SERVICE_UNAVAILABLE},
};
use pacer_foundation::api::Code;
use serde_json::{Map, Value, json};
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

pub const DELEGATE_FLAGS: &[Flag] = &[
    Flag::valued("title", "<text>", "short task title"),
    Flag::path("brief-file", "<path|->", "a JSON brief; - reads input"),
    Flag::valued("goal", "<text>", "what to do"),
    Flag::path("repo", "<dir>", "repository (default: current directory)"),
    Flag::valued("kind", "<k>", "task kind"),
    Flag::valued("scope", "<s>", "files the task may touch"),
    Flag::valued("acceptance", "<cmd>", "command that must pass"),
    Flag::valued(
        "acceptance-timeout-min",
        "<n>",
        "minutes the acceptance command may run",
    ),
    Flag::boolean(
        "acceptance-pipefail",
        "run the acceptance command with pipefail",
    ),
    Flag::valued("constraints", "<s>", "constraints for the executor"),
    Flag::valued("context", "<s>", "background for the executor"),
    Flag::valued("executor", "<id>", "pin an executor"),
    Flag::valued("difficulty", "<simple|standard|complex>", "how hard it is"),
    Flag::valued("model", "<id>", "model to use"),
    Flag::valued("timeout-min", "<n>", "minutes before the task times out"),
    Flag::boolean("wait", "wait for the task to settle"),
    Flag::boolean("json", "print the JSON the operation returned"),
    Flag::boolean("force", "start even when the same brief is already active"),
    Flag::valued("worktree", "current|new|auto", "where the task works"),
    Flag::valued(
        "worktree-base",
        "default|head",
        "what a new worktree starts from",
    ),
    Flag::valued("worktree-reason", "<text>", "why this placement"),
    Flag::boolean("interactive", "a conversation task with a live terminal"),
    Flag::valued("group", "<name>", "lanes sharing a named parent worktree"),
    Flag::boolean("no-grant", "start without a work grant"),
];

const ID: &[Arg] = &[Arg::required("task-id", "the task")];
pub const WAIT_ARGS: &[Arg] = ID;
pub const STOP_ARGS: &[Arg] = ID;
pub const RETRY_ARGS: &[Arg] = ID;
pub const WAIT_FLAGS: &[Flag] = &[
    Flag {
        kind: FlagKind::Int { min: 1, max: 3000 },
        ..Flag::valued(
            "timeout",
            "<seconds>",
            "give up after this long (default 600)",
        )
    },
    Flag::boolean("json", "print the JSON the operation returned"),
];
pub const JSON_FLAG: &[Flag] = &[Flag::boolean(
    "json",
    "print the JSON the operation returned",
)];
pub const RETRY_FLAGS: &[Flag] = &[
    Flag::valued("executor", "<id>", "run the retry on this executor"),
    Flag::boolean("json", "print the JSON the operation returned"),
];

/// The kinds a task may have, in the order the schema lists them.
const KINDS: [&str; 11] = [
    "boilerplate",
    "tests",
    "docs",
    "rename",
    "migration",
    "feature",
    "debug",
    "refactor",
    "performance",
    "unfamiliar-code",
    "research",
];
const ALIASES: [(&str, &str); 6] = [
    ("bugfix", "debug"),
    ("fix", "debug"),
    ("bug", "debug"),
    ("test", "tests"),
    ("doc", "docs"),
    ("perf", "performance"),
];
const TERMINAL: [&str; 6] = [
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];
/// The task timeout when the brief names none (`DEFAULT_TIMEOUT_MIN`).
const DEFAULT_TIMEOUT_MIN: f64 = 30.0;
/// The longest one `task.wait` call may block.
const WAIT_SLICE: u64 = 3000;

fn terminal(task: &Value) -> bool {
    TERMINAL.contains(&text(&task["state"]))
}

/// Levenshtein distance over UTF-16 code units, as the TypeScript `distance`.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut next = vec![i];
        for j in 1..=b.len() {
            let same = usize::from(a[i - 1] != b[j - 1]);
            next.push((next[j - 1] + 1).min(row[j] + 1).min(row[j - 1] + same));
        }
        row = next;
    }
    row[b.len()]
}

/// `parseDelegateKind`: a kind, an alias of one, or an error naming the closest kind.
pub(crate) fn parse_kind(value: &str) -> Result<String, CliError> {
    if KINDS.contains(&value) {
        return Ok(value.to_owned());
    }
    if let Some((_, kind)) = ALIASES.iter().find(|(alias, _)| *alias == value) {
        return Ok((*kind).to_owned());
    }
    let closest = KINDS
        .iter()
        .min_by_key(|kind| distance(value, kind))
        .copied()
        .unwrap_or("feature");
    Err(CliError::invalid(format!(
        "unknown kind \"{value}\" (allowed: {}); did you mean \"{closest}\"?",
        KINDS.join(", ")
    )))
}

/// `path.resolve`: absolute, with `.` and `..` folded away.
fn resolve(path: &str) -> PathBuf {
    let joined = std::env::current_dir().unwrap_or_default().join(path);
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `Number(text)` for a flag, refused as the TypeScript schema refused NaN.
fn number(key: &str, value: &str) -> Result<Value, CliError> {
    let trimmed = value.trim();
    let parsed = if trimmed.is_empty() {
        Some(0.0)
    } else {
        trimmed.parse::<f64>().ok().filter(|n| n.is_finite())
    };
    match parsed {
        Some(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Ok(json!(n as i64)),
        Some(n) => Ok(json!(n)),
        None => Err(CliError::invalid(format!(
            "{key}: Invalid input: expected number, received NaN"
        ))),
    }
}

/// The brief the flags describe: `--brief-file` first, each flag over it.
fn brief(inv: &Invocation<'_>) -> Result<Map<String, Value>, CliError> {
    let mut raw = Map::new();
    if let Some(file) = inv.args.flag("brief-file") {
        let body = if file == "-" {
            let mut body = String::new();
            std::io::stdin()
                .read_to_string(&mut body)
                .map(|_| body)
                .map_err(|e| CliError::invalid(format!("cannot read the brief: {e}")))
        } else {
            std::fs::read_to_string(file)
                .map_err(|e| CliError::invalid(format!("cannot read {file}: {e}")))
        }?;
        match serde_json::from_str::<Value>(&body) {
            Ok(Value::Object(map)) => raw = map,
            Ok(_) => return Err(CliError::invalid("brief must be a JSON object")),
            Err(e) => return Err(CliError::invalid(format!("brief is not valid JSON: {e}"))),
        }
    }
    for key in [
        "title",
        "goal",
        "scope",
        "acceptance",
        "constraints",
        "context",
        "kind",
        "executor",
        "difficulty",
        "model",
        "worktree",
        "group",
    ] {
        if let Some(value) = inv.args.flag(key) {
            raw.insert(key.into(), json!(value));
        }
    }
    if inv.args.has("acceptance-pipefail") {
        raw.insert("acceptance_pipefail".into(), json!(true));
    }
    if let Some(repo) = inv.args.flag("repo") {
        raw.insert("repo".into(), json!(resolve(repo).to_string_lossy()));
    }
    for (flag, key) in [
        ("acceptance-timeout-min", "acceptance_timeout_min"),
        ("timeout-min", "timeout_min"),
    ] {
        if let Some(value) = inv.args.flag(flag) {
            raw.insert(key.into(), number(key, value)?);
        }
    }
    for (flag, key) in [
        ("worktree-base", "worktree_base"),
        ("worktree-reason", "worktree_reason"),
    ] {
        if let Some(value) = inv.args.flag(flag) {
            raw.insert(key.into(), json!(value));
        }
    }
    if inv.args.has("interactive") {
        raw.insert("interactive".into(), json!(true));
    }
    if inv.args.has("no-grant") {
        raw.insert("grant".into(), json!(false));
    }
    if let Some(kind) = raw.get("kind").and_then(Value::as_str) {
        let kind = parse_kind(kind)?;
        raw.insert("kind".into(), json!(kind));
    }
    if !raw.contains_key("repo") {
        let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
        raw.insert("repo".into(), json!(cwd.to_string_lossy()));
    }
    Ok(raw)
}

fn not_running(what: &str) -> CliError {
    let mut error = CliError::new(
        Code::Unavailable,
        format!("service_not_running: {what} needs the pacer service, which is not running"),
    )
    .hint("Start pacer serve, then run the command again.");
    error.exit = Some(1);
    error
}

/// What the delegation operations answer in process: they are carried out by a front door.
fn needs_front_door(error: &CliError) -> bool {
    error.code == Code::Unavailable && error.message.contains("requires a front door")
}

/// Whether the command reaches the running service. An `Err` is a refusal that stands.
fn reaches_service(inv: &mut Invocation<'_>, op: &str) -> Result<bool, CliError> {
    match inv.client_for(op) {
        Ok(client) => Ok(client.kind() == Kind::Http),
        Err(e) if e.code == Code::NotAllowed && e.message == SERVICE_UNAVAILABLE => Ok(false),
        Err(e) => Err(e),
    }
}

/// An in-process answer only records the change; say who carries it out.
fn note_no_service(inv: &mut Invocation<'_>, op: &str, what: &str) {
    if matches!(reaches_service(inv, op), Ok(false)) {
        inv.io.error_line(&format!(
            "pacer: no service is running; {what} when pacer serve runs"
        ));
    }
}

/// The refusals an executor or orchestrator session gets before any connection.
fn gate(inv: &Invocation<'_>, op: &str, params: &Map<String, Value>) -> Result<(), CliError> {
    let cwd = std::env::current_dir().ok();
    caller_policy::check(inv.env, op, params, cwd.as_deref()).map(|_| ())
}

fn warnings(inv: &mut Invocation<'_>, result: &Value) {
    for warning in result["warnings"].as_array().into_iter().flatten() {
        inv.io.error_line(&match warning {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    }
}

fn placement_note(task: &Value) -> Option<String> {
    let p = &task["placement"];
    (p["requested"] == "current" && p["mode"] == "new")
        .then(|| format!("placement: current overridden to new ({})", text(&p["why"])))
}

/// A float that holds a whole number prints as the integer, as JavaScript spells it.
fn whole_numbers(value: &mut Value) {
    match value {
        Value::Number(n) => {
            if let Some(f) = n
                .as_f64()
                .filter(|f| n.is_f64() && f.fract() == 0.0 && f.abs() < 9e15)
            {
                *value = Value::from(f as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(whole_numbers),
        Value::Object(map) => map.values_mut().for_each(whole_numbers),
        _ => {}
    }
}

/// An operation's task summary as the TypeScript CLI printed it: `kind` and
/// `requested_executor` are left out when the task has none, not printed as null.
fn ts_summary(mut summary: Value) -> Value {
    if let Some(map) = summary.as_object_mut() {
        // Rebuilt rather than `remove`d from: removing from an ordered map moves the last key
        // into the gap, and the key order is the contract with the TypeScript output.
        *map = std::mem::take(map)
            .into_iter()
            .filter(|(key, value)| {
                !(value.is_null() && matches!(key.as_str(), "kind" | "requested_executor"))
            })
            .collect();
    }
    summary
}

/// The stored task record as the TypeScript CLI printed it (`--json` of `delegate`): the record
/// the store holds, without the caller's delivery hint, absent fields left out and whole numbers
/// printed as integers. The operations return views of it, so the record is read, without
/// touching the store, from this CLI's own `PACER_HOME`. The call that created the task was
/// in process, or authenticated with this home's token file, which only a service of this home
/// accepts; so the task is in this home. A record that cannot be read there is the operation's
/// own summary.
fn record(inv: &Invocation<'_>, id: &str, fallback: &Value) -> Value {
    match stored(&inv.env.pacer_home, id) {
        Some(mut record) => {
            if let Some(map) = record.as_object_mut() {
                // Rebuilt, not `remove`d from, to keep the store's key order.
                *map = std::mem::take(map)
                    .into_iter()
                    .filter(|(key, value)| key != "callerReach" && !value.is_null())
                    .collect();
            }
            whole_numbers(&mut record);
            record
        }
        None => ts_summary(fallback.clone()),
    }
}

/// The task record in `home`, read without creating, migrating or locking anything.
fn stored(home: &Path, id: &str) -> Option<Value> {
    let store = pacer_store::read_only::open_read_only(&home.join("state/tasks.db"))
        .ok()
        .flatten()?;
    let text: String = store
        .db
        .query_row("SELECT record FROM tasks WHERE id=?", [id], |r| r.get(0))
        .ok()?;
    serde_json::from_str(&text).ok()
}

/// The task as `task.get` shows it, for the text report.
fn show(inv: &mut Invocation<'_>, id: &str) -> Result<String, CliError> {
    let task = inv
        .call("task.get", json!({"id": id}))
        .map_err(service_hint)?;
    Ok(render_task(&task))
}

/// Waits for the task, a slice at a time, until it settles or `total` seconds pass.
fn settle(inv: &mut Invocation<'_>, id: &str, total: u64, first: Value) -> Result<Value, CliError> {
    let deadline = Instant::now() + Duration::from_secs(total);
    let mut latest = first;
    while !terminal(&latest) {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs();
        if left == 0 {
            break;
        }
        latest = inv.call(
            "task.wait",
            json!({"id": id, "timeout_s": left.min(WAIT_SLICE)}),
        )?;
    }
    Ok(latest)
}

pub fn delegate(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let json_out = inv.args.has("json");
    let wait = inv.args.has("wait");
    let mut params = brief(inv)?;
    gate(inv, "task.delegate", &params)?;
    params.insert("source".into(), json!("cli"));
    if inv.args.has("force") {
        params.insert("force".into(), json!(true));
    }
    let timeout_min = params
        .get("timeout_min")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_TIMEOUT_MIN);
    if wait && !reaches_service(inv, "task.delegate")? {
        return Err(not_running("--wait"));
    }
    let created = inv
        .call("task.delegate", Value::Object(params))
        .map_err(|e| {
            if needs_front_door(&e) {
                not_running("delegating a task")
            } else {
                service_hint(e)
            }
        })?;
    warnings(inv, &created);
    let id = text(&created["task_id"]).to_owned();
    if !wait {
        if json_out {
            let shown = record(inv, &id, &created);
            inv.io.line(&pretty(&shown, 1));
        } else {
            let mut out = format!("{id} queued");
            if let Some(note) = placement_note(&created) {
                out = format!("{out}\n{note}");
            }
            inv.io.line(&out);
        }
        return Ok(0);
    }
    // The task's own limit, three times over, and a minute: the TypeScript ceiling.
    let total = (timeout_min * 60.0 * 3.0 + 60.0) as u64;
    let done = settle(inv, &id, total, created).map_err(|mut e| {
        e.exit = Some(1);
        service_hint(e)
    })?;
    if json_out {
        let shown = record(inv, &id, &done);
        inv.io.line(&pretty(&shown, 1));
    } else {
        let report = show(inv, &id).map_err(|mut e| {
            e.exit = Some(1);
            e
        })?;
        inv.io.line(&report);
    }
    Ok(i32::from(done["state"] != "done"))
}

pub fn wait(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = inv.args.pos(0).unwrap_or_default().to_owned();
    let seconds: u64 = inv
        .args
        .flag("timeout")
        .map_or(600, |s| s.parse().unwrap_or(600));
    let running = reaches_service(inv, "task.wait")?;
    // Without the service nothing moves the task: a settled one is read at once, any other
    // would wait for nobody.
    let params = json!({"id": id, "timeout_s": if running { seconds } else { 1 }});
    // In process the operation answers a settled task and refuses one still active.
    let result = inv.call("task.wait", params).map_err(|e| {
        if e.code == Code::Unavailable && e.message.contains("requires supervision") {
            not_running("waiting for an unfinished task")
        } else {
            service_hint(e)
        }
    })?;
    if !running && !terminal(&result) {
        return Err(not_running("waiting for an unfinished task"));
    }
    if inv.args.has("json") {
        inv.io.line(&pretty(&ts_summary(result.clone()), 1));
    } else {
        let report = show(inv, &id)?;
        inv.io.line(&report);
    }
    Ok(if terminal(&result) { 0 } else { 2 })
}

pub fn stop(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = inv.args.pos(0).unwrap_or_default().to_owned();
    // In process the operation records the stop of a task that is not running; stopping a
    // running one needs the service, which holds its executor.
    let result = inv.call("task.stop", json!({"id": id})).map_err(|e| {
        if e.message.contains("bridge unavailable") {
            not_running("stopping a running task")
        } else {
            service_hint(e)
        }
    })?;
    note_no_service(inv, "task.stop", "the stop takes effect");
    if inv.args.has("json") {
        inv.io.line(&pretty(&ts_summary(result), 1));
    } else {
        let shown = result["task_id"].as_str().unwrap_or(&id);
        let state = result["state"].as_str().unwrap_or("stopped");
        inv.io.line(&format!("{shown} {state}"));
    }
    Ok(0)
}

pub fn retry(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = inv.args.pos(0).unwrap_or_default().to_owned();
    let mut params = json!({"id": id});
    if let Some(executor) = inv.args.flag("executor").filter(|e| !e.is_empty()) {
        params["executor"] = json!(executor);
    }
    if let Some(map) = params.as_object() {
        gate(inv, "task.retry", map)?;
    }
    let result = inv.call("task.retry", params).map_err(|e| {
        if needs_front_door(&e) {
            not_running("retrying a task")
        } else {
            service_hint(e)
        }
    })?;
    let retried = &result["retry"];
    if inv.args.has("json") {
        inv.io.line(&pretty(&ts_summary(retried.clone()), 1));
        return Ok(0);
    }
    let new = text(&retried["task_id"]);
    let of = text(&result["of"]["task_id"]);
    inv.io.line(&if new == of {
        format!("{id} queued (managed retry)")
    } else {
        format!("{new} queued (retry of {of})")
    });
    Ok(0)
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
