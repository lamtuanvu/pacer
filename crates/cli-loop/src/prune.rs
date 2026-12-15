//! `tasks prune [--dry-run] [--json]` and `tasks restore <task-id> [--json]`: archive old settled
//! tasks and bring one back. The operations (`task.prune`, `task.restore`) do the work; the text
//! is the TypeScript layout built from the fields they return.
use crate::common::{service_hint, stringify, text};
use crate::lifecycle::gate;
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Map, Value, json};

pub const PRUNE_FLAGS: &[Flag] = &[
    Flag::boolean("dry-run", "report what would be archived and move nothing"),
    Flag::boolean("json", "print the JSON the operation returned"),
];
pub const RESTORE_ARGS: &[Arg] = &[Arg::required("task-id", "the archived task")];
pub const RESTORE_FLAGS: &[Flag] = &[Flag::boolean(
    "json",
    "print the JSON the operation returned",
)];

/// A number as JavaScript template text prints it.
fn count(value: &Value) -> String {
    match value.as_f64() {
        Some(n) if n.fract() == 0.0 && n.abs() < 9e15 => (n as i64).to_string(),
        Some(n) => n.to_string(),
        None => "undefined".into(),
    }
}

/// The text of a prune result: each task, its archive and files, then the totals.
pub(crate) fn render_prune(result: &Value) -> String {
    let tasks: Vec<&Value> = result["tasks"].as_array().into_iter().flatten().collect();
    let mut lines = Vec::new();
    for task in &tasks {
        lines.push(format!(
            "{} -> {}",
            text(&task["id"]),
            text(&task["archivePath"])
        ));
        for file in task["files"].as_array().into_iter().flatten() {
            lines.push(format!("  {}", text(file)));
        }
    }
    lines.push(format!(
        "{} {} tasks; {} bytes saved; {} bytes removed from working set",
        if result["dryRun"] == true {
            "would archive"
        } else {
            "archived"
        },
        tasks.len(),
        count(&result["bytesSaved"]),
        count(&result["workingSetBytes"]),
    ));
    lines.join("\n")
}

/// The result with its keys in the order the TypeScript `PruneResult` was built.
pub(crate) fn ts_order(result: &Value) -> Value {
    let mut out = Map::new();
    for key in ["dryRun", "tasks", "bytesSaved", "workingSetBytes"] {
        if let Some(value) = result.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(map) = result.as_object() {
        for (key, value) in map {
            out.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    Value::Object(out)
}

pub fn prune(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let mut params = Map::new();
    params.insert("dry_run".into(), json!(inv.args.has("dry-run")));
    gate(inv, "task.prune", &params)?;
    let result = inv
        .call("task.prune", Value::Object(params))
        .map_err(service_hint)?;
    if inv.args.has("json") {
        inv.io.line(&stringify(&ts_order(&result), Some(1)));
    } else {
        inv.io.line(&render_prune(&result));
    }
    Ok(0)
}

pub fn restore(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = inv.args.pos(0).unwrap_or_default().to_owned();
    let mut params = Map::new();
    params.insert("id".into(), json!(id));
    gate(inv, "task.restore", &params)?;
    let task = inv
        .call("task.restore", Value::Object(params))
        .map_err(service_hint)?;
    if inv.args.has("json") {
        inv.io.line(&stringify(&task, Some(1)));
    } else {
        inv.io.line(&format!("restored {id}"));
    }
    Ok(0)
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
