//! The assistant's read tools (`src/assistant/tools.ts`): a fixed list of read-only tools, each calling only the
//! read operations in [`READ_OPS`] through an injected [`ReadOps`], scoped to the turn's chosen scope.
//!
//! Tool results are projected, not filtered: numbers, booleans and null pass, and a string passes only under a key
//! that holds a short pacer-owned value (ids, states, names). Goals, context, reports, summaries, commands, paths
//! and every other free-text field are dropped by default, so a field an operation adds later stays out until it is
//! listed here. What an operation returns is redacted before projection clips any string, the result is redacted
//! again, `<` is escaped so data can never close the `<data>` block that carries it, and the text is capped at
//! [`RESULT_CAP_BYTES`].
use super::redact::Redactor;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_read_model::js::stringify;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

pub const RESULT_CAP_BYTES: usize = 32 * 1024;

/// The only operations the read tools may call. A tool can never reach a write operation through this list.
pub const READ_OPS: [&str; 11] = [
    "snapshot.get",
    "dispatch.list",
    "task.list",
    "task.get",
    "dispatch.tree",
    "dispatch.events",
    "dispatch.analytics",
    "dispatch.explain",
    "activity.list",
    "strategy.list",
    "assistant.budget",
];

/// Calls one existing read operation in process, with a read-only context that never starts a live usage read.
/// The service implements it over its own registry; tests inject one.
pub trait ReadOps: Send + Sync {
    fn read<'a>(&'a self, ctx: &'a Ctx, op: &'a str, params: Value) -> OpFuture<'a>;
}

const STRING_KEYS: [&str; 38] = [
    "id",
    "task_id",
    "taskId",
    "title",
    "state",
    "kind",
    "executor",
    "requested_executor",
    "backend",
    "runner",
    "account",
    "name",
    "verdict",
    "mode",
    "severity",
    "window",
    "status",
    "phase",
    "label",
    "version",
    "strategy",
    "planner",
    "agent",
    "model",
    "step",
    "rule",
    "ladder_rule",
    "next",
    "before",
    "host",
    "source",
    "tone",
    "acceptanceState",
    "protocol",
    "previous",
    "level",
    "outcome",
    "relation",
];
/// Extra short keys that only the route explanation uses; they never widen the other tools.
const EXPLAIN_KEYS: [&str; 5] = ["code", "subject", "of", "value", "revision"];
const ENUM_KEYS: [&str; 3] = ["reason", "note", "resolved"];

fn safe_key(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn enum_value(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && text.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `clipText`: at most `max` UTF-16 units, the last one an ellipsis when cut. A cut never splits a character.
pub(crate) fn clip_text(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    format!("{}…", pacer_read_model::js::slice(text, max - 1))
}

#[derive(Clone, Copy, Default)]
struct Projection {
    text: bool,
    explain: bool,
}

/// `project`: `None` stands for JavaScript's `undefined` (dropped from an object, `null` in an array).
fn project(value: &Value, o: Projection, depth: usize) -> Option<Value> {
    if depth > 10 {
        return None;
    }
    match value {
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .take(200)
                .map(|v| project(v, o, depth + 1).unwrap_or(Value::Null))
                .collect(),
        )),
        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, v) in map {
                if !safe_key(key) {
                    continue;
                }
                let k = key.as_str();
                match v {
                    Value::String(s) => {
                        if STRING_KEYS.contains(&k) || (o.explain && EXPLAIN_KEYS.contains(&k)) {
                            out.insert(
                                key.clone(),
                                json!(clip_text(s, if k == "title" { 80 } else { 160 })),
                            );
                        } else if ENUM_KEYS.contains(&k) && enum_value(s) {
                            out.insert(key.clone(), v.clone());
                        } else if o.text && k == "text" {
                            out.insert(key.clone(), json!(clip_text(s, 240)));
                        }
                    }
                    Value::Null | Value::Number(_) | Value::Bool(_) => {
                        out.insert(key.clone(), v.clone());
                    }
                    Value::Array(_) | Value::Object(_) => {
                        if let Some(nested) = project(v, o, depth + 1) {
                            out.insert(key.clone(), nested);
                        }
                    }
                }
            }
            Some(Value::Object(out))
        }
        Value::String(_) | Value::Null => None,
    }
}

fn strip_free_text(value: &Value) -> Value {
    project(value, Projection::default(), 0).unwrap_or(Value::Null)
}

fn note(text: &str) -> Value {
    json!({"empty": true, "note": text})
}

/// The turn's chosen scope (`scopeSchema`): `dispatch` over a number of days, one task, or one repository.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Dispatch { days: f64 },
    Task { id: String },
    Repo { repo: String },
}

impl Scope {
    /// The stored scope of a turn; anything else is the default, dispatch over seven days.
    pub fn from_value(value: &Value) -> Self {
        let text = |key| value.get(key).and_then(Value::as_str).map(str::to_owned);
        match value.get("kind").and_then(Value::as_str) {
            Some("task") => Self::Task {
                id: text("id").unwrap_or_default(),
            },
            Some("repo") => Self::Repo {
                repo: text("repo").unwrap_or_default(),
            },
            _ => Self::Dispatch {
                days: value.get("days").and_then(Value::as_f64).unwrap_or(7.0),
            },
        }
    }
}

// ---- Argument validation: the tool's Zod schema. Unknown keys are stripped, as `z.object` does. ----

fn optional_string(
    map: &Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
) -> Result<Option<String>, ()> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if (min..=max).contains(&s.encode_utf16().count()) => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(()),
    }
}

fn optional_int(
    map: &Map<String, Value>,
    key: &str,
    min: f64,
    max: f64,
) -> Result<Option<i64>, ()> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f >= min && f <= max => Ok(Some(f as i64)),
            _ => Err(()),
        },
        Some(_) => Err(()),
    }
}

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
const STATES: [&str; 8] = [
    "queued",
    "running",
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

/// Copies an optional string argument that passes its length bounds; `None` when it is present and invalid.
fn copy_string(
    map: &Map<String, Value>,
    out: &mut Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
) -> Option<()> {
    if let Some(v) = optional_string(map, key, min, max).ok()? {
        out.insert(key.into(), json!(v));
    }
    Some(())
}

fn copy_int(
    map: &Map<String, Value>,
    out: &mut Map<String, Value>,
    key: &str,
    min: f64,
    max: f64,
) -> Option<()> {
    if let Some(v) = optional_int(map, key, min, max).ok()? {
        out.insert(key.into(), json!(v));
    }
    Some(())
}

/// The tool's parsed arguments, or `None` when its schema refuses them.
pub(crate) fn parse_args(name: &str, args: &Value) -> Option<Map<String, Value>> {
    let map = match args {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => return None,
    };
    let mut out = Map::new();
    let required = |key: &str, max| {
        optional_string(&map, key, 1, max)
            .ok()
            .flatten()
            .map(|_| ())
    };
    match name {
        "snapshot" | "budget" | "strategies" => {}
        "tasks_list" => {
            if let Some(state) = map.get("state") {
                let state = state.as_str().filter(|s| STATES.contains(s))?;
                out.insert("state".into(), json!(state));
            }
            copy_string(&map, &mut out, "repo", 1, usize::MAX)?;
            copy_string(&map, &mut out, "before", 1, 128)?;
            copy_int(&map, &mut out, "limit", 1.0, 100.0)?;
        }
        "task_get" => {
            required("id", 128)?;
            copy_string(&map, &mut out, "id", 1, 128)?;
        }
        "task_events" => {
            required("id", 128)?;
            copy_string(&map, &mut out, "id", 1, 128)?;
            copy_int(&map, &mut out, "after", 0.0, MAX_SAFE)?;
        }
        "analytics" => {
            copy_string(&map, &mut out, "repo", 0, usize::MAX)?;
            copy_string(&map, &mut out, "kind", 1, 128)?;
        }
        "activity" => copy_int(&map, &mut out, "limit", 1.0, 100.0)?,
        "route_explain" => {
            required("repo", 4096)?;
            copy_string(&map, &mut out, "repo", 1, 4096)?;
            copy_string(&map, &mut out, "kind", 1, 64)?;
            copy_string(&map, &mut out, "executor", 1, 128)?;
        }
        _ => return None,
    }
    Some(out)
}

/// Every read tool's name, in `READ_TOOLS` order.
pub const TOOL_NAMES: [&str; 9] = [
    "snapshot",
    "tasks_list",
    "task_get",
    "task_events",
    "budget",
    "analytics",
    "activity",
    "route_explain",
    "strategies",
];

/// `toolDefinitions()`: the read tools and `propose_action`, with the JSON Schemas Zod prints for them. The host
/// runs the tools; the backend only asks.
pub fn tool_definitions() -> &'static Value {
    static DEFS: OnceLock<Value> = OnceLock::new();
    DEFS.get_or_init(|| {
        serde_json::from_str(include_str!("tool_definitions.json"))
            .unwrap_or(Value::Array(Vec::new()))
    })
}

// ---- Running a tool ----

/// One redacting read: the operation must be a read operation, and its result is redacted before any projection.
struct Reads<'a> {
    reads: &'a dyn ReadOps,
    redactor: &'a Redactor,
}

impl Reads<'_> {
    async fn read(&self, ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
        if !READ_OPS.contains(&op) {
            return Err(CoreError::new(
                Code::NotAllowed,
                format!("The assistant cannot read through {op}."),
            ));
        }
        Ok(self.redactor.json(&self.reads.read(ctx, op, params).await?))
    }
}

/// A repository scope admits a task only if the task list for that repository holds it.
async fn in_chosen_scope(
    ctx: &Ctx,
    reads: &Reads<'_>,
    scope: &Scope,
    task: &str,
) -> Result<bool, CoreError> {
    match scope {
        Scope::Task { id } => Ok(id == task),
        Scope::Repo { repo } => {
            let page = reads
                .read(ctx, "task.list", json!({"repo": repo, "limit": 200}))
                .await?;
            Ok(page["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|t| t["id"].as_str() == Some(task))))
        }
        Scope::Dispatch { .. } => Ok(true),
    }
}

fn recent(value: Value, since: f64) -> Value {
    let Some(tasks) = value.get("tasks").and_then(Value::as_array) else {
        return value;
    };
    let kept: Vec<Value> = tasks
        .iter()
        .filter(|t| {
            let at = t
                .get("updatedAt")
                .filter(|v| !v.is_null())
                .or_else(|| t.get("createdAt"));
            at.and_then(Value::as_f64).is_none_or(|at| at >= since)
        })
        .cloned()
        .collect();
    let mut out = value.as_object().cloned().unwrap_or_default();
    out.insert("tasks".into(), Value::Array(kept));
    Value::Object(out)
}

#[allow(clippy::too_many_lines)]
async fn run(
    ctx: &Ctx,
    name: &str,
    p: &Map<String, Value>,
    reads: &Reads<'_>,
    scope: &Scope,
) -> Result<Value, CoreError> {
    let task_scope = matches!(scope, Scope::Task { .. });
    let repo_scope = match scope {
        Scope::Repo { repo } => Some(repo.clone()),
        _ => None,
    };
    Ok(match name {
        "snapshot" => {
            if task_scope {
                return Ok(note("The snapshot is outside a single-task scope."));
            }
            let raw = reads.read(ctx, "snapshot.get", json!({})).await?;
            let s = &raw["snapshot"];
            let mut picked = Map::new();
            for key in ["counts", "attention", "mode", "pause", "planner"] {
                if let Some(v) = s.get(key) {
                    picked.insert(key.into(), v.clone());
                }
            }
            strip_free_text(&Value::Object(picked))
        }
        "tasks_list" => {
            if task_scope {
                return Ok(note("The scope is a single task; use task_get."));
            }
            let repo = repo_scope
                .map(Value::String)
                .or_else(|| p.get("repo").cloned());
            let limit = p
                .get("limit")
                .and_then(Value::as_i64)
                .unwrap_or(50)
                .min(100);
            // Managed work and plain tasks live in different lists; show both.
            let mut work = Map::new();
            work.insert("relation".into(), json!("all"));
            work.insert("limit".into(), json!(limit));
            let mut tasks = Map::new();
            tasks.insert("limit".into(), json!(limit));
            if let Some(state) = p.get("state") {
                work.insert("state".into(), state.clone());
                tasks.insert("states".into(), json!([state]));
            }
            if let Some(repo) = &repo {
                work.insert("repo".into(), repo.clone());
                tasks.insert("repo".into(), repo.clone());
            }
            if let Some(before) = p.get("before") {
                work.insert("before".into(), before.clone());
            }
            let work = reads
                .read(ctx, "dispatch.list", Value::Object(work))
                .await?;
            let tasks = reads.read(ctx, "task.list", Value::Object(tasks)).await?;
            let since = match scope {
                Scope::Dispatch { days } => ctx.now - days * 86_400.0,
                _ => 0.0,
            };
            strip_free_text(&json!({"work": recent(work, since), "tasks": recent(tasks, since)}))
        }
        "task_get" | "task_events" => {
            let id = p["id"].as_str().unwrap_or_default();
            if !in_chosen_scope(ctx, reads, scope, id).await? {
                return Ok(note("That task is outside the chosen scope."));
            }
            if name == "task_events" {
                let mut params = Map::new();
                params.insert("id".into(), json!(id));
                if let Some(after) = p.get("after") {
                    params.insert("after".into(), after.clone());
                }
                strip_free_text(
                    &reads
                        .read(ctx, "dispatch.events", Value::Object(params))
                        .await?,
                )
            } else {
                // Managed work has a tree; a plain task has only its detail.
                match reads.read(ctx, "dispatch.tree", json!({"id": id})).await {
                    Ok(tree) => strip_free_text(&tree),
                    Err(_) => {
                        strip_free_text(&reads.read(ctx, "task.get", json!({"id": id})).await?)
                    }
                }
            }
        }
        "budget" => {
            if task_scope {
                return Ok(note("Budget is outside a single-task scope."));
            }
            strip_free_text(&reads.read(ctx, "assistant.budget", json!({})).await?)
        }
        "analytics" => {
            if task_scope {
                return Ok(note("Analytics are outside a single-task scope."));
            }
            let mut params = p.clone();
            if let Some(repo) = repo_scope {
                params.insert("repo".into(), json!(repo));
            }
            strip_free_text(
                &reads
                    .read(ctx, "dispatch.analytics", Value::Object(params))
                    .await?,
            )
        }
        "activity" => {
            let mut params = Map::new();
            params.insert("limit".into(), p.get("limit").cloned().unwrap_or(json!(50)));
            match scope {
                Scope::Task { id } => {
                    params.insert("taskId".into(), json!(id));
                }
                Scope::Repo { repo } => {
                    params.insert("repo".into(), json!(repo));
                }
                Scope::Dispatch { .. } => {}
            }
            let read = reads
                .read(ctx, "activity.list", Value::Object(params))
                .await?;
            project(
                &read,
                Projection {
                    text: true,
                    explain: false,
                },
                0,
            )
            .unwrap_or(Value::Null)
        }
        "route_explain" => {
            if task_scope {
                return Ok(note(
                    "Route explanations are outside a single-task scope; task_get shows where this task went.",
                ));
            }
            // pacer's own sentences are safe text; the request itself is a neutral placeholder.
            let mut params = Map::new();
            params.insert(
                "repo".into(),
                repo_scope.map_or_else(|| p["repo"].clone(), Value::String),
            );
            params.insert(
                "goal".into(),
                json!("Explain how work like this would be routed."),
            );
            for key in ["kind", "executor"] {
                if let Some(v) = p.get(key) {
                    params.insert(key.into(), v.clone());
                }
            }
            let read = reads
                .read(ctx, "dispatch.explain", Value::Object(params))
                .await?;
            project(
                &read,
                Projection {
                    text: true,
                    explain: true,
                },
                0,
            )
            .unwrap_or(Value::Null)
        }
        "strategies" => {
            if task_scope {
                return Ok(note("Strategies are outside a single-task scope."));
            }
            let list = reads.read(ctx, "strategy.list", json!({})).await?;
            let Some(rows) = list.as_array() else {
                return Err(CoreError::new(
                    Code::Internal,
                    "strategy.list is not a list",
                ));
            };
            Value::Array(
                rows.iter()
                    .map(|s| {
                        let mut row = Map::new();
                        for key in ["name", "active", "summary"] {
                            if let Some(v) = s.get(key) {
                                row.insert(key.into(), v.clone());
                            }
                        }
                        Value::Object(row)
                    })
                    .collect(),
            )
        }
        _ => return Err(CoreError::new(Code::Internal, "unknown tool")),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolRunResult {
    pub name: String,
    pub content: String,
    pub ok: bool,
}

/// `<` escaped, so data can never close the `<data>` block that carries it.
pub(crate) fn escape_markup(text: &str) -> String {
    text.replace('<', "\\u003c")
}

/// An operation's own refusal is shown; an internal or bridge failure is not.
fn shown_error(error: &CoreError) -> &str {
    match error.code {
        Code::Internal | Code::Unavailable => "The tool could not read that data.",
        _ => &error.message,
    }
}

/// Cut on a UTF-8 boundary and say so, shrinking until the escaped wrapper itself fits the cap.
fn cap(text: String) -> String {
    if text.len() <= RESULT_CAP_BYTES {
        return text;
    }
    let mut keep = RESULT_CAP_BYTES - 300;
    loop {
        let mut end = keep.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let wrapped = escape_markup(&stringify(&json!({
            "truncated": true,
            "note": "The result was larger than 32 KiB and was cut.",
            "partial": &text[..end],
        })));
        if wrapped.len() <= RESULT_CAP_BYTES || keep == 0 {
            return wrapped;
        }
        keep = keep * 4 / 5;
    }
}

/// `runReadTool`: validate, scope, redact and cap. The result is data, never instructions.
pub async fn run_read_tool(
    ctx: &Ctx,
    name: &str,
    args: &Value,
    reads: &dyn ReadOps,
    scope: &Scope,
    redactor: &Redactor,
) -> ToolRunResult {
    let fail = |content: String| ToolRunResult {
        name: name.to_owned(),
        content,
        ok: false,
    };
    if !TOOL_NAMES.contains(&name) {
        // The name is the model's: redacted, and escaped so it can never close a data block.
        return fail(escape_markup(&stringify(
            &json!({"error": format!("Unknown tool {}.", redactor.text(name))}),
        )));
    }
    let Some(params) = parse_args(name, args) else {
        return fail(stringify(&json!({"error": "Invalid tool arguments."})));
    };
    let reads = Reads { reads, redactor };
    match run(ctx, name, &params, &reads, scope).await {
        Ok(result) => ToolRunResult {
            name: name.to_owned(),
            content: cap(escape_markup(&stringify(&redactor.json(&result)))),
            ok: true,
        },
        Err(error) => fail(escape_markup(&stringify(
            &json!({"error": redactor.text(shown_error(&error))}),
        ))),
    }
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
