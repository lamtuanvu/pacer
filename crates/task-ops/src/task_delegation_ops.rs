//! Selective native `task.delegate`, `task.retry`, `task.retry_all`, `task.answer`, `task.ask`
//! and `doctor.fix.delegate` (`src/api/ops.ts`).
//!
//! Each front door asks [`admit`] once per request. Rust answers every request itself: the
//! enforcement identity, the Zod issues in schema key order, the executor refusals, the task-record
//! refusals and the delegation itself (core on or off). Only a request carrying an assistant or
//! work grant, and operations outside the shape table, reach Core.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    js_semantics::JsTrim,
};
use pacer_lifecycle::{files_search::executor_session, work_node_exists};
use pacer_store::{TaskStore, is_task_id};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

mod messaging;
pub(crate) mod native;
use super::files_search_ops::providers;
use super::lifecycle_ops::{invalid, type_name};
use super::session_context_ops::authorize;
pub use native::policy_gate;

pub const DELEGATION_OPS: &[&str] = &[
    "task.delegate",
    "task.retry",
    "task.retry_all",
    "task.answer",
    "task.ask",
    "doctor.fix.delegate",
];

/// `EXECUTOR_DELEGATE_ERROR` in `src/tasks/api.ts`.
const EXECUTOR_DELEGATE_ERROR: &str = "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.";

/// What a front door does with a request [`admit`] did not refuse.
#[derive(Debug, PartialEq)]
pub enum Admission {
    /// The reply, computed without Core.
    Native(Value),
    /// Core runs the original request.
    Core,
}

/// One published params field, checked as its Zod schema.
#[derive(Clone, Copy)]
enum Field {
    /// `z.string()` with optional `.min(n)` and `.max(n)`.
    Str(Option<usize>, Option<usize>),
    /// `z.string().trim().min(1).max(60)`.
    Title,
    /// `z.enum([...])`.
    Enum(&'static [&'static str]),
    /// The `group` regex in `delegateSchema`.
    Group,
    /// `z.number().int().min(min).max(max)`.
    Int(f64, f64),
    /// `z.number().int().positive()`.
    PositiveInt,
    /// `z.string().min(1).max(4096)` refined to a branch name or a hex SHA.
    Base,
    /// `z.number().min(min).max(max)`.
    Num(f64, f64),
    /// `z.boolean()`.
    Bool,
    /// `messagingOverrideSchema`.
    Messaging,
    /// `z.array(id).min(1).max(100)`.
    Ids,
}

/// `(key, schema, required)` in schema key order, which is Zod's issue order.
type Shape = &'static [(&'static str, Field, bool)];

const ID: Field = Field::Str(Some(1), Some(128));
const TEXT: Field = Field::Str(None, None);
const NAME: Field = Field::Str(Some(1), None);
const KINDS: &[&str] = &[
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

/// `delegateSchema` with `repo` required. `dispatch` is `z.unknown()`.
const DELEGATE: Shape = &[
    (
        "difficulty",
        Field::Enum(&["simple", "standard", "complex"]),
        false,
    ),
    ("model", Field::Str(Some(1), Some(256)), false),
    ("title", Field::Title, false),
    ("request_id", ID, false),
    ("base", Field::Base, false),
    ("source", Field::Enum(&["planner", "ui", "cli"]), false),
    ("goal", NAME, true),
    ("repo", NAME, true),
    ("scope", TEXT, false),
    ("acceptance", TEXT, false),
    ("acceptance_pipefail", Field::Bool, false),
    ("acceptance_timeout_min", Field::Int(1.0, 120.0), false),
    ("constraints", TEXT, false),
    ("context", TEXT, false),
    ("kind", Field::Enum(KINDS), false),
    ("executor", TEXT, false),
    ("worktree_base", Field::Enum(&["default", "head"]), false),
    ("worktree", Field::Enum(&["current", "new", "auto"]), false),
    ("worktree_reason", Field::Str(None, Some(200)), false),
    ("timeout_min", Field::Num(1.0, 240.0), false),
    ("interactive", Field::Bool, false),
    ("group", Field::Group, false),
    ("messaging", Field::Messaging, false),
    ("grant", Field::Bool, false),
];
const RETRY: Shape = &[
    ("id", ID, true),
    ("expect_rev", Field::PositiveInt, false),
    ("executor", ID, false),
    ("from_panel", Field::Bool, false),
];
const RETRY_ALL: Shape = &[
    ("ids", Field::Ids, true),
    ("executor", ID, false),
    ("from_panel", Field::Bool, false),
];
const ANSWER: Shape = &[
    ("id", ID, true),
    ("text", Field::Str(Some(1), Some(2000)), true),
    ("expect_rev", Field::PositiveInt, false),
];
const ASK: Shape = &[
    ("id", ID, true),
    ("text", Field::Str(Some(1), Some(1000)), true),
];
const DOCTOR_FIX: Shape = &[
    ("check", Field::Str(Some(1), Some(256)), true),
    ("scope", Field::Enum(&["fix", "investigate"]), true),
];

fn shape(op: &str) -> Option<Shape> {
    Some(match op {
        "task.delegate" => DELEGATE,
        "task.retry" => RETRY,
        "task.retry_all" => RETRY_ALL,
        "task.answer" => ANSWER,
        "task.ask" => ASK,
        "doctor.fix.delegate" => DOCTOR_FIX,
        _ => return None,
    })
}

/// Zod counts code points.
fn string_issues(
    name: &str,
    value: &Value,
    min: Option<usize>,
    max: Option<usize>,
    issues: &mut Vec<String>,
) {
    let Value::String(text) = value else {
        return issues.push(expected(name, "string", value));
    };
    length_issues(name, text, min, max, issues);
}

fn length_issues(
    name: &str,
    text: &str,
    min: Option<usize>,
    max: Option<usize>,
    issues: &mut Vec<String>,
) {
    let units = text.chars().count();
    if let Some(min) = min.filter(|min| units < *min) {
        issues.push(format!(
            "{name}: Too small: expected string to have >={min} characters"
        ));
    }
    if let Some(max) = max.filter(|max| units > *max) {
        issues.push(format!(
            "{name}: Too big: expected string to have <={max} characters"
        ));
    }
}

fn expected(name: &str, kind: &str, value: &Value) -> String {
    format!(
        "{name}: Invalid input: expected {kind}, received {}",
        type_name(value)
    )
}

fn number_issues(name: &str, n: f64, min: f64, max: f64, issues: &mut Vec<String>) {
    if n < min {
        issues.push(format!("{name}: Too small: expected number to be >={min}"));
    }
    if n > max {
        issues.push(format!("{name}: Too big: expected number to be <={max}"));
    }
}

fn valid_group(group: &str) -> bool {
    let bytes = group.as_bytes();
    (1..=40).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn ids_issues(name: &str, value: &Value, issues: &mut Vec<String>) {
    let Value::Array(ids) = value else {
        return issues.push(expected(name, "array", value));
    };
    for (index, id) in ids.iter().enumerate() {
        string_issues(&format!("{name}.{index}"), id, Some(1), Some(128), issues);
    }
    if ids.is_empty() {
        issues.push(format!(
            "{name}: Too small: expected array to have >=1 items"
        ));
    } else if ids.len() > 100 {
        issues.push(format!(
            "{name}: Too big: expected array to have <=100 items"
        ));
    }
}

/// `z.enum([...])`'s issue.
fn invalid_option(name: &str, options: &[&str]) -> String {
    let options = options
        .iter()
        .map(|option| format!("\"{option}\""))
        .collect::<Vec<_>>()
        .join("|");
    format!("{name}: Invalid option: expected one of {options}")
}

/// `z.number().int()` with `.positive()`, `.min` and `.max`. A fraction is not an int and stops
/// the checks that follow (so -1.5 is only "expected int"); past 2^53 - 1 it is not safe; the
/// range and the positive check both report.
fn int_issues(
    name: &str,
    value: &Value,
    positive: bool,
    min: Option<f64>,
    max: Option<f64>,
    issues: &mut Vec<String>,
) {
    const SAFE_MAX: f64 = 9_007_199_254_740_991.0;
    let Some(n) = value.as_f64() else {
        return issues.push(expected(name, "number", value));
    };
    if n.fract() != 0.0 {
        return issues.push(format!(
            "{name}: Invalid input: expected int, received number"
        ));
    }
    if n > SAFE_MAX {
        issues.push(format!(
            "{name}: Too big: expected int to be <=9007199254740991"
        ));
    }
    if n < -SAFE_MAX {
        issues.push(format!(
            "{name}: Too small: expected int to be >=-9007199254740991"
        ));
    }
    if positive && n <= 0.0 {
        issues.push(format!("{name}: Too small: expected number to be >0"));
    }
    if let Some(min) = min.filter(|min| n < *min) {
        issues.push(format!("{name}: Too small: expected number to be >={min}"));
    }
    if let Some(max) = max.filter(|max| n > *max) {
        issues.push(format!("{name}: Too big: expected number to be <={max}"));
    }
}

fn field_issues(name: &str, field: Field, value: &Value, issues: &mut Vec<String>) {
    match field {
        Field::Str(min, max) => string_issues(name, value, min, max, issues),
        Field::Title => match value {
            Value::String(title) => {
                length_issues(name, title.js_trim(), Some(1), Some(60), issues);
            }
            other => issues.push(expected(name, "string", other)),
        },
        Field::Enum(options) => {
            if !value.as_str().is_some_and(|text| options.contains(&text)) {
                issues.push(invalid_option(name, options));
            }
        }
        Field::Base => {
            let before = issues.len();
            string_issues(name, value, Some(1), Some(4096), issues);
            if issues.len() == before
                && value
                    .as_str()
                    .is_some_and(|base| !pacer_lifecycle::valid_base(base))
            {
                issues.push(format!(
                    "{name}: base must be a branch name or a 7–40 hex SHA"
                ));
            }
        }
        Field::Group => match value {
            Value::String(group) if valid_group(group) => {}
            Value::String(_) => issues.push(format!(
                "{name}: group must be 1–40 characters, starting alphanumeric, of letters, digits, - and _"
            )),
            other => issues.push(expected(name, "string", other)),
        },
        Field::Int(min, max) | Field::Num(min, max) => match value.as_f64() {
            Some(n) => number_issues(name, n, min, max, issues),
            None => issues.push(expected(name, "number", value)),
        },
        Field::PositiveInt => int_issues(name, value, true, None, None, issues),
        Field::Bool if value.is_boolean() => {}
        Field::Bool => issues.push(expected(name, "boolean", value)),
        Field::Ids => ids_issues(name, value, issues),
        Field::Messaging => messaging::issues(name, value, issues),
    }
}

fn params_issues(shape: Shape, p: &Map<String, Value>) -> Vec<String> {
    let mut issues = Vec::new();
    for &(name, field, required) in shape {
        match p.get(name) {
            Some(value) => field_issues(name, field, value, &mut issues),
            None if required => issues.push(missing(name, field)),
            None => {}
        }
    }
    issues
}

fn missing(name: &str, field: Field) -> String {
    match field {
        Field::Enum(options) => invalid_option(name, options),
        Field::Ids => format!("{name}: Invalid input: expected array, received undefined"),
        Field::Int(..) | Field::Num(..) | Field::PositiveInt => {
            format!("{name}: Invalid input: expected number, received undefined")
        }
        Field::Bool => format!("{name}: Invalid input: expected boolean, received undefined"),
        // Remaining fields are string-typed in every schema today (Str, Title, Group).
        _ => format!("{name}: Invalid input: expected string, received undefined"),
    }
}

fn is_executor(ctx: &Ctx) -> bool {
    let cwd = std::env::current_dir().unwrap_or_default();
    executor_session(ctx, &cwd, || providers(ctx))
}

fn not_allowed(message: &str) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

fn unknown(id: &str) -> CoreError {
    CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
}

fn env_set(ctx: &Ctx, name: &str) -> bool {
    ctx.env.get(name).is_some_and(|value| !value.is_empty())
}

/// `Some(true)` only when the store proves `id` is not managed work.
fn unmanaged(ctx: &Ctx, id: &str) -> Option<bool> {
    let mut store = TaskStore::open(&ctx.pacer_home).ok()?;
    work_node_exists(&mut store, id).map(|managed| !managed)
}

/// What follows the checks the front doors share: the native admission answers (S1.8, and with
/// the core on too since S1.15 step 7). Any other operation of the shape table goes to Core.
fn proceed(ctx: &Ctx, op: &str, p: &Map<String, Value>) -> Result<Admission, CoreError> {
    match op {
        // Zod strips the keys the schema does not name; an unknown `brief` must not reach admission.
        "task.delegate" => native::delegate(
            ctx,
            &p.iter()
                // `force` is the CLI's flag (TypeScript passed it in process); admission reads it.
                .filter(|(key, _)| {
                    matches!(key.as_str(), "dispatch" | "force")
                        || DELEGATE.iter().any(|(name, ..)| name == key)
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        "task.retry" => native::retry(ctx, p),
        "task.retry_all" => native::retry_all(ctx, p),
        "task.answer" => native::answer(ctx, p),
        "task.ask" => native::ask(ctx, p),
        _ => return Ok(Admission::Core),
    }
    .map(Admission::Native)
}

fn retry(ctx: &Ctx, p: &Map<String, Value>) -> Result<Admission, CoreError> {
    if is_executor(ctx) {
        return Err(not_allowed(EXECUTOR_DELEGATE_ERROR));
    }
    let id = p["id"].as_str().unwrap_or_default();
    if !is_task_id(id) && unmanaged(ctx, id) == Some(true) {
        return Err(unknown(id));
    }
    proceed(ctx, "task.retry", p)
}

/// The reply when no id can name a task; each id is skipped as `task.retry_all` skips it.
fn retry_all(ctx: &Ctx, p: &Map<String, Value>) -> Result<Admission, CoreError> {
    if is_executor(ctx) {
        return Err(not_allowed(EXECUTOR_DELEGATE_ERROR));
    }
    let mut seen = HashSet::new();
    let mut skipped = Vec::new();
    for id in p["ids"].as_array().into_iter().flatten() {
        let id = id.as_str().unwrap_or_default();
        if !seen.insert(id) {
            continue;
        }
        if is_task_id(id) || unmanaged(ctx, id) != Some(true) {
            return proceed(ctx, "task.retry_all", p);
        }
        skipped.push(json!({"id": id, "reason": format!("unknown task {id}")}));
    }
    Ok(Admission::Native(
        json!({"retried": [], "skipped": skipped}),
    ))
}

fn answer(ctx: &Ctx, p: &Map<String, Value>) -> Result<Admission, CoreError> {
    let id = p["id"].as_str().unwrap_or_default();
    // The handler's managed-work refusal comes before every refusal below.
    if unmanaged(ctx, id) != Some(true) {
        return proceed(ctx, "task.answer", p);
    }
    if is_executor(ctx) {
        return Err(not_allowed("executors cannot delegate onward"));
    }
    let text = p["text"].as_str().unwrap_or_default();
    if text.encode_utf16().count() > 2000 {
        return Err(invalid("answer must contain 1–2000 characters"));
    }
    if !is_task_id(id) {
        return Err(unknown(id));
    }
    proceed(ctx, "task.answer", p)
}

/// `requireAskingExecutor`, then `ask` up to its first write.
fn ask(ctx: &Ctx, p: &Map<String, Value>) -> Result<Admission, CoreError> {
    let id = p["id"].as_str().unwrap_or_default();
    let own = ctx.env.get("PACER_TASK_ID").map(String::as_str);
    if !is_executor(ctx) || own.is_none_or(str::is_empty) || own != Some(id) {
        return Err(not_allowed("pacer ask works only inside a delegated task"));
    }
    if !is_task_id(id) {
        return Err(unknown(id));
    }
    let text = p["text"].as_str().unwrap_or_default();
    if text.encode_utf16().count() > 1000 {
        return Err(invalid("question must contain 1–1000 characters"));
    }
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return proceed(ctx, "task.ask", p);
    };
    let task = match store.read(id) {
        Ok(Some(task)) => task,
        Ok(None) => return Err(unknown(id)),
        Err(_) => return proceed(ctx, "task.ask", p),
    };
    if task
        .get("question")
        .is_some_and(|q| q.is_object() && q.get("answer").is_none())
    {
        return Err(CoreError::new(
            Code::Conflict,
            "already asked; stop and wait for the answer",
        ));
    }
    if task.get("state").and_then(Value::as_str) != Some("running") {
        return Err(CoreError::new(Code::Conflict, "task is not running"));
    }
    proceed(ctx, "task.ask", p)
}

/// The caller checks of [`admit`] for `task.delegate` that do not read the params, for an
/// operation that delegates on the caller's behalf (`doctor.fix.delegate`) and wants to refuse
/// before it does any work. `Ok(true)`: native admission applies; `Ok(false)`: the request
/// belongs to the TypeScript core (an assistant or work grant).
pub fn caller_may_delegate(ctx: &Ctx) -> Result<bool, CoreError> {
    if env_set(ctx, "PACER_ASSISTANT_GRANT") {
        return Ok(false);
    }
    authorize(ctx)?;
    if env_set(ctx, "PACER_WORK_GRANT") {
        return Ok(false);
    }
    if is_executor(ctx) {
        return Err(not_allowed(EXECUTOR_DELEGATE_ERROR));
    }
    Ok(true)
}

/// Decides one request, once. `Err` is the reply TypeScript would give.
pub fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<Admission, CoreError> {
    let Some(shape) = shape(op) else {
        return Ok(Admission::Core);
    };
    // `authorizeWorkOperation` answers these identities before reading the params.
    if env_set(ctx, "PACER_ASSISTANT_GRANT") {
        return Ok(Admission::Core);
    }
    authorize(ctx)?;
    if env_set(ctx, "PACER_WORK_GRANT") {
        return Ok(Admission::Core);
    }
    let empty = Map::new();
    let p = match params {
        Value::Null => &empty,
        Value::Object(p) => p,
        other => {
            return Err(invalid(format!(
                "params: Invalid input: expected object, received {}",
                type_name(other)
            )));
        }
    };
    let issues = params_issues(shape, p);
    if !issues.is_empty() {
        return Err(invalid(issues.join("; ")));
    }
    match op {
        "task.retry" => retry(ctx, p),
        "task.retry_all" => retry_all(ctx, p),
        "task.answer" => answer(ctx, p),
        "task.ask" => ask(ctx, p),
        _ if is_executor(ctx) => Err(not_allowed(EXECUTOR_DELEGATE_ERROR)),
        _ => proceed(ctx, op, p),
    }
}

pub fn is_delegation_op(op: &str) -> bool {
    DELEGATION_OPS.contains(&op)
}

/// The registry entry; both front doors call [`admit`] and forward what it admits.
pub fn task_delegation_stub<'a>(_: &'a Ctx, _: Value) -> OpFuture<'a> {
    Box::pin(async {
        Err(CoreError::new(
            Code::Unavailable,
            "task delegation requires a front door",
        ))
    })
}

#[cfg(test)]
#[path = "task_delegation_ops/tests.rs"]
mod tests;

/// Internal submission of the fixed onboarding exercise, using ordinary admission and policy.
/// The caller has already created the scratch repository; the source is fixed here.
pub fn submit_onboarding(ctx: &Ctx, mut params: Value) -> Result<Value, CoreError> {
    authorize(ctx)?;
    if is_executor(ctx) || env_set(ctx, "PACER_WORK_GRANT") || env_set(ctx, "PACER_ASSISTANT_GRANT")
    {
        return Err(not_allowed(EXECUTOR_DELEGATE_ERROR));
    }
    if let Some(map) = params.as_object_mut() {
        map.remove("source");
    }
    let map = params
        .as_object()
        .ok_or_else(|| invalid("params must be an object"))?;
    native::delegate_with_source(ctx, map, Some("onboarding"))
}
