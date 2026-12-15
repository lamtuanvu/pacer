//! `pacer tasks [<task-id>] [--all] [--json] [--include-run-steps]`: recent tasks, or one task.
//! `task.list` and `task.get` answer the views the app reads; the text is the TypeScript layout
//! built from those fields, and `--json` is the TypeScript `summarizeTask` shape (a bare array for
//! the list), rebuilt from the same views. Fields the views do not carry are left out; see
//! `summarize`.
use crate::common::{pretty, service_hint, text, truthy};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::api::Code;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub const ARGS: &[Arg] = &[Arg::optional("task-id", "show one task")];
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print the JSON the operation returned"),
    Flag::boolean("all", "every task, including dismissed ones"),
    Flag::boolean("include-run-steps", "include workflow step tasks"),
];

/// The widest page `task.list` returns.
const PAGE: u64 = 200;

/// The most time `tasks --json` spends reading task details. The list view has no attempts or
/// result, so TypeScript's `summarizeTask` rows need one `task.get` per row (the default list is
/// the service limit, 20 rows; `--all` has no limit). Reads are sequential and the first
/// transport, auth or service error aborts the command (a dead service costs one client
/// timeout, never rows x timeout); only a task that vanished between the list and the get
/// (`not_found`) falls back to its list row. Past this budget the command fails instead of
/// printing a partial list.
const DETAIL_BUDGET: Duration = Duration::from_secs(60);

/// Reads every page when `all`, else one: stops when the list ends, a page is empty or the
/// cursor does not advance (a service repeating a cursor would otherwise loop forever).
fn list_pages(
    mut call: impl FnMut(Value) -> Result<Value, CliError>,
    mut params: Value,
    all: bool,
    rows: &mut Vec<Value>,
) -> Result<(), CliError> {
    let mut seen: Vec<String> = Vec::new();
    loop {
        let page = call(params.clone())?;
        let batch = page["tasks"].as_array().cloned().unwrap_or_default();
        let empty = batch.is_empty();
        rows.extend(batch);
        let Some(next) = page["next"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        if !all || empty || seen.contains(&next) {
            return Ok(());
        }
        params["before"] = json!(next);
        seen.push(next);
    }
}

/// `summarizeTask` for each list row, with its detail read through `get`.
fn detail_rows(
    rows: &[Value],
    budget: Duration,
    mut get: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Result<Vec<Value>, CliError> {
    let start = Instant::now();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if start.elapsed() >= budget {
            return Err(
                CliError::new(Code::Unavailable, "reading task details took too long").hint(
                    "Narrow the list (drop --all) or read one task: pacer tasks <id> --json.",
                ),
            );
        }
        let detail = match get(&row["id"]) {
            Ok(detail) => detail,
            Err(e) if matches!(e.code, Code::NotFound | Code::UnknownTask) => row.clone(),
            Err(e) => return Err(e),
        };
        out.push(summarize(row, &detail));
    }
    Ok(out)
}

pub fn tasks(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let json = inv.args.has("json");
    if let Some(id) = inv.args.pos(0).map(str::to_owned) {
        let task = inv
            .call("task.get", json!({"id": id}))
            .map_err(service_hint)?;
        if json {
            inv.io.line(&pretty(&summarize(&task, &task), 1));
        } else {
            let note = control_note(inv, &task);
            inv.io
                .line([render_task(&task), note].join("\n").trim_end_matches('\n'));
        }
        return Ok(0);
    }
    let all = inv.args.has("all");
    let mut params = json!({"include_run_steps": inv.args.has("include-run-steps")});
    if all {
        params["all"] = json!(true);
        params["limit"] = json!(PAGE);
    }
    let mut rows = Vec::new();
    list_pages(
        |p| inv.call("task.list", p).map_err(service_hint),
        params,
        all,
        &mut rows,
    )?;
    if json {
        let summaries = detail_rows(&rows, DETAIL_BUDGET, |id| {
            inv.call("task.get", json!({"id": id}))
                .map_err(service_hint)
        })?;
        inv.io.line(&pretty(&Value::Array(summaries), 1));
        return Ok(0);
    }
    if rows.is_empty() {
        inv.io.line("no tasks yet");
        return Ok(0);
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let note = control_note(inv, row);
            let line = list_line(row);
            if note.is_empty() {
                line
            } else {
                format!("{line}  {note}")
            }
        })
        .collect();
    inv.io.line(&lines.join("\n"));
    Ok(0)
}

/// `clean(viewerName(label))` of the TypeScript session note.
fn viewer(label: &str) -> String {
    let name = ["app:", "cli:"]
        .iter()
        .find_map(|p| label.strip_prefix(p))
        .unwrap_or(label);
    let name = if name.is_empty() {
        "another viewer"
    } else {
        name
    };
    name.chars()
        .filter(|c| !matches!(*c, '\u{0}'..='\u{1f}' | '\u{7f}'))
        .collect()
}

/// The note on a running task: who typed last, or who controls the terminal. Best effort, as the
/// TypeScript `controlProgress`: a failed or empty answer adds nothing (`task.session` answers
/// from the running service only).
fn control_note(inv: &mut Invocation<'_>, task: &Value) -> String {
    if text(&task["state"]) != "running" {
        return String::new();
    }
    let Ok(info) = inv.call("task.session", json!({"id": task["id"]})) else {
        return String::new();
    };
    if let Some(active) = info["active"].as_str().filter(|a| !a.is_empty()) {
        format!("last input from {}", viewer(active))
    } else if let Some(controller) = info["controller"].as_str().filter(|c| !c.is_empty()) {
        format!("controlled from {}", viewer(controller))
    } else {
        String::new()
    }
}

/// The TypeScript `summarizeTask` shape, from the list view (`row`) and the detail (`detail`).
/// Not carried by `task.list` or `task.get` and so left out: `difficulty`, `difficultySource`,
/// `model` (top level), `requested_executor`, `executor_fallback`, `current_attempt` (only
/// approximated while running), and in `result` the `files` text, `model`, and the acceptance
/// `exitCode`, `shell` and `hint`.
pub(crate) fn summarize(row: &Value, detail: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if truthy(&detail["archived"]) {
        out.insert("archived".into(), json!(true));
        out.insert("archive_path".into(), detail["archivePath"].clone());
    }
    out.insert("task_id".into(), row["id"].clone());
    out.insert("title".into(), row["title"].clone());
    out.insert("goal".into(), row["goal"].clone());
    out.insert("state".into(), row["state"].clone());
    out.insert("kind".into(), detail["kind"].clone());
    out.insert(
        "placement".into(),
        detail.get("placement").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "queue".into(),
        detail.get("queue").cloned().unwrap_or(Value::Null),
    );
    if truthy(&detail["stopPending"]) {
        out.insert("stop_pending".into(), detail["stopPending"].clone());
    }
    let attempts: Vec<Value> = detail["attempts"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|a| {
            let mut attempt = serde_json::Map::new();
            attempt.insert("executor".into(), a["executor"].clone());
            attempt.insert(
                "model".into(),
                a.get("model").cloned().unwrap_or(Value::Null),
            );
            attempt.insert(
                "account".into(),
                a["usageAtStart"]
                    .get("account")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            for (to, from) in [
                ("exit_code", "exitCode"),
                ("limit_hit", "limitHit"),
                ("timed_out", "timedOut"),
                ("log", "log"),
            ] {
                if let Some(v) = a.get(from) {
                    attempt.insert(to.into(), v.clone());
                }
            }
            Value::Object(attempt)
        })
        .collect();
    out.insert("attempts".into(), Value::Array(attempts));
    if text(&row["state"]) == "running" && truthy(&row["attemptStartedAt"]) {
        out.insert(
            "current_attempt".into(),
            json!({"executor": row["executor"], "account": row["account"],
                   "model": row["model"], "started_at": row["attemptStartedAt"]}),
        );
    }
    for (to, from) in [("question", "question"), ("reviewRequest", "reviewRequest")] {
        if truthy(&detail[from]) {
            out.insert(to.into(), detail[from].clone());
        }
    }
    let result = if detail["summary"].is_string() {
        let mut result = serde_json::Map::new();
        result.insert("executor".into(), row["executor"].clone());
        if truthy(&row["model"]) {
            result.insert("model".into(), row["model"].clone());
        }
        if matches!(text(&detail["acceptance"]["state"]), "passed" | "failed") {
            result.insert(
                "acceptance".into(),
                json!({"cmd": detail["acceptance"]["cmd"],
                       "passed": detail["acceptance"]["state"] == "passed"}),
            );
        }
        result.insert("report".into(), detail["summary"].clone());
        Value::Object(result)
    } else {
        Value::Null
    };
    out.insert("result".into(), result);
    for key in ["review", "resolved"] {
        out.insert(key.into(), detail.get(key).cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

/// `executor · account · model` of the attempt shown: the view already picked it.
fn attempt(task: &Value) -> (String, String) {
    let executor = task["executor"]
        .as_str()
        .filter(|e| !e.is_empty())
        .unwrap_or("-")
        .to_owned();
    let detail = [&task["account"], &task["model"]]
        .iter()
        .filter(|v| truthy(v))
        .map(|v| text(v).to_owned())
        .collect::<Vec<_>>()
        .join(" · ");
    (executor, detail)
}

fn fallback(task: &Value) -> Option<String> {
    let f = &task["executorFallback"];
    truthy(f).then(|| {
        format!(
            "requested {}, ran on {}: {}",
            text(&f["requested"]),
            text(&f["executor"]),
            text(&f["reason"])
        )
    })
}

fn placement(task: &Value) -> Option<String> {
    let p = &task["placement"];
    truthy(&p["mode"]).then(|| format!("{} ({})", text(&p["mode"]), text(&p["why"])))
}

/// One row of the list: id, state, executor, goal and the notes a row can carry.
pub(crate) fn list_line(task: &Value) -> String {
    let (executor, detail) = attempt(task);
    let goal: String = text(&task["goal"]).chars().take(60).collect();
    let mut line = format!(
        "{}  {:<8}  {:<12}{}  {goal}",
        text(&task["id"]),
        text(&task["state"]),
        executor,
        if detail.is_empty() {
            String::new()
        } else {
            format!("  {detail}")
        }
    );
    if let Some(f) = task["executorFallback"]
        .as_object()
        .filter(|f| !f.is_empty())
    {
        line.push_str(&format!(
            "  (requested {}: {})",
            f.get("requested").and_then(Value::as_str).unwrap_or(""),
            f.get("reason").and_then(Value::as_str).unwrap_or("")
        ));
    }
    if let Some(p) = placement(task) {
        line.push_str(&format!("  {p}"));
    }
    line
}

fn attempts_line(task: &Value) -> Option<String> {
    let attempts = task["attempts"].as_array().filter(|a| !a.is_empty())?;
    let rows: Vec<String> = attempts
        .iter()
        .map(|a| {
            let exit = match &a["exitCode"] {
                Value::Number(n) => n.to_string(),
                _ => "null".into(),
            };
            format!(
                "{} (exit {exit}{}{})",
                text(&a["executor"]),
                if truthy(&a["limitHit"]) {
                    ", limit"
                } else {
                    ""
                },
                if truthy(&a["timedOut"]) {
                    ", timed out"
                } else {
                    ""
                }
            )
        })
        .collect();
    Some(format!("attempts: {}", rows.join(" > ")))
}

fn file_line(file: &Value) -> String {
    match file {
        Value::String(s) => s.clone(),
        other => {
            let path = text(&other["path"]);
            match other["status"].as_str() {
                Some(status) if !status.is_empty() => format!("{status} {path}"),
                _ => path.to_owned(),
            }
        }
    }
}

/// The last 1500 characters, as `report.slice(-1500)`.
fn tail(report: &str) -> &str {
    let count = report.chars().count();
    if count <= 1500 {
        return report;
    }
    let skip = report
        .char_indices()
        .nth(count - 1500)
        .map_or(0, |(i, _)| i);
    &report[skip..]
}

/// `renderTask`: the id line, goal, repo, notes and, once the task has a result, its files,
/// acceptance and report.
pub(crate) fn render_task(task: &Value) -> String {
    let (executor, detail) = attempt(task);
    let repo = task["repo"]["path"]
        .as_str()
        .or_else(|| task["brief"]["repo"].as_str())
        .unwrap_or("");
    let goal = task["brief"]["goal"]
        .as_str()
        .or_else(|| task["goal"].as_str())
        .unwrap_or("");
    let mut lines = vec![
        format!(
            "{}  {}  executor: {executor}{}",
            text(&task["id"]),
            text(&task["state"]),
            if detail.is_empty() {
                String::new()
            } else {
                format!(" · {detail}")
            }
        ),
        format!("goal: {goal}"),
        format!("repo: {repo}"),
    ];
    if truthy(&task["archived"]) {
        let path = task["archivePath"]
            .as_str()
            .or(task["archive_path"].as_str());
        lines.push(format!("archive: {}", path.unwrap_or("")));
    }
    if let Some(f) = fallback(task) {
        lines.push(format!("executor: {f}"));
    }
    if let Some(p) = placement(task) {
        lines.push(format!("placement: {p}"));
    }
    lines.extend(attempts_line(task));
    let acceptance = &task["acceptance"];
    let finished = task["summary"].is_string()
        || task["files"].as_array().is_some_and(|f| !f.is_empty())
        || matches!(text(&acceptance["state"]), "passed" | "failed");
    if finished {
        let files: Vec<String> = task["files"]
            .as_array()
            .map_or_else(Vec::new, |f| f.iter().map(file_line).collect());
        lines.push(format!(
            "files:\n{}",
            if files.is_empty() {
                "(none)".to_owned()
            } else {
                files.join("\n")
            }
        ));
        if matches!(text(&acceptance["state"]), "passed" | "failed") {
            let verdict = if acceptance["state"] == "passed" {
                "pass"
            } else {
                "FAIL"
            };
            let extra = [
                acceptance["exitCode"]
                    .is_number()
                    .then(|| format!("exit {}", acceptance["exitCode"])),
                Some(text(&acceptance["shell"]).to_owned()).filter(|s| !s.is_empty()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            lines.push(format!(
                "acceptance: {} -> {verdict}{}",
                text(&acceptance["cmd"]),
                if extra.is_empty() {
                    String::new()
                } else {
                    format!(" ({extra})")
                }
            ));
            if let Some(hint) = acceptance["hint"].as_str().filter(|h| !h.is_empty()) {
                lines.push(format!("  hint: {hint}"));
            }
        }
        lines.push(format!("report:\n{}", tail(text(&task["summary"]))));
    }
    lines.join("\n")
}

#[cfg(test)]
#[path = "tasks_tests.rs"]
mod tests;
