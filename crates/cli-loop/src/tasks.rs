//! `pacer tasks [<task-id>] [--all] [--json] [--include-run-steps]`: recent tasks, or one task.
//! `task.list` and `task.get` answer the views the app reads; the text is the TypeScript layout
//! built from those fields.
use crate::common::{pretty, service_hint, text, truthy};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Value, json};

pub const ARGS: &[Arg] = &[Arg::optional("task-id", "show one task")];
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print the JSON the operation returned"),
    Flag::boolean("all", "every task, including dismissed ones"),
    Flag::boolean("include-run-steps", "include workflow step tasks"),
];

/// The widest page `task.list` returns.
const PAGE: u64 = 200;

pub fn tasks(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let json = inv.args.has("json");
    if let Some(id) = inv.args.pos(0).map(str::to_owned) {
        let task = inv
            .call("task.get", json!({"id": id}))
            .map_err(service_hint)?;
        if json {
            inv.io.line(&pretty(&task, 1));
        } else {
            inv.io.line(&render_task(&task));
        }
        return Ok(0);
    }
    let all = inv.args.has("all");
    let mut params = json!({"include_run_steps": inv.args.has("include-run-steps")});
    if all {
        params["all"] = json!(true);
        params["limit"] = json!(PAGE);
    }
    let mut page = inv
        .call("task.list", params.clone())
        .map_err(service_hint)?;
    // `--all` has no limit: follow the cursor until the list ends.
    while all && let Some(next) = page["next"].as_str().map(str::to_owned) {
        params["before"] = json!(next);
        let more = inv.call("task.list", params.clone())?;
        let mut rows = page["tasks"].as_array().cloned().unwrap_or_default();
        rows.extend(more["tasks"].as_array().cloned().unwrap_or_default());
        page = json!({"tasks": rows, "next": more["next"]});
    }
    if json {
        inv.io.line(&pretty(&page, 1));
        return Ok(0);
    }
    let rows = page["tasks"].as_array().map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        inv.io.line("no tasks yet");
    } else {
        inv.io
            .line(&rows.iter().map(list_line).collect::<Vec<_>>().join("\n"));
    }
    Ok(0)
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
            lines.push(format!(
                "acceptance: {} -> {verdict}",
                text(&acceptance["cmd"])
            ));
        }
        lines.push(format!("report:\n{}", tail(text(&task["summary"]))));
    }
    lines.join("\n")
}

#[cfg(test)]
#[path = "tasks_tests.rs"]
mod tests;
