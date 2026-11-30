//! Task text renderers ported from `src/cli.ts:299-325`, `:396-407` and
//! `src/tasks/api.ts:98-114`. Pure `Value` in / `String` out.

use serde_json::Value;

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

fn number(value: Option<&Value>) -> String {
    value
        .map(|value| {
            if let Some(number) = value.as_i64() {
                number.to_string()
            } else if let Some(number) = value.as_u64() {
                number.to_string()
            } else if let Some(number) = value.as_f64() {
                format!("{number}")
            } else {
                value.to_string()
            }
        })
        .unwrap_or_default()
}

pub fn fallback_text(fallback: &Value) -> String {
    format!(
        "requested {}, ran on {}: {}",
        text(fallback.get("requested")),
        text(fallback.get("executor")),
        text(fallback.get("reason"))
    )
}

/// `attemptLine` (`src/tasks/api.ts:108-114`) as `executor · account · model`.
pub fn attempt_line(task: &Value) -> (String, String, String) {
    let current = task.get("pendingAttempt");
    let attempts = task.get("attempts").and_then(Value::as_array);
    let last = attempts.and_then(|attempts| attempts.last());
    let result = task.get("result").filter(|value| !value.is_null());
    let (executor, account, model) = if let Some(current) = current {
        (
            text(task.get("executor")).to_owned(),
            text(current.get("usageAtStart").and_then(|u| u.get("account"))).to_owned(),
            text(current.get("model")).to_owned(),
        )
    } else if let Some(result) = result {
        (
            if !text(result.get("executor")).is_empty() {
                text(result.get("executor")).to_owned()
            } else if !text(task.get("executor")).is_empty() {
                text(task.get("executor")).to_owned()
            } else {
                text(last.and_then(|a| a.get("executor"))).to_owned()
            },
            text(last.and_then(|a| a.get("account"))).to_owned(),
            if !text(result.get("model")).is_empty() {
                text(result.get("model")).to_owned()
            } else {
                text(last.and_then(|a| a.get("model"))).to_owned()
            },
        )
    } else {
        (
            text(last.and_then(|a| a.get("executor"))).to_owned(),
            text(last.and_then(|a| a.get("account"))).to_owned(),
            text(last.and_then(|a| a.get("model"))).to_owned(),
        )
    };
    (
        if executor.is_empty() { "-".to_owned() } else { executor },
        account,
        model,
    )
}

fn detail(task: &Value) -> String {
    let (_, account, model) = attempt_line(task);
    [account, model]
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `renderTask` (`src/cli.ts:301-325`).
pub fn render_task(task: &Value) -> String {
    let (executor, _, _) = attempt_line(task);
    let mut lines = vec![
        format!(
            "{}  {}  executor: {}{}{}",
            text(task.get("id")),
            text(task.get("state")),
            executor,
            if detail(task).is_empty() { "" } else { " · " },
            detail(task)
        ),
        format!("goal: {}", task.get("brief").and_then(|b| b.get("goal")).and_then(Value::as_str).unwrap_or_default()),
        format!("repo: {}", task.get("brief").and_then(|b| b.get("repo")).and_then(Value::as_str).unwrap_or_default()),
    ];
    if task.get("archived").and_then(Value::as_bool).unwrap_or(false) {
        lines.push(format!("archive: {}", text(task.get("archivePath"))));
    }
    if let Some(fallback) = task.get("executorFallback").filter(|value| !value.is_null()) {
        lines.push(format!("executor: {}", fallback_text(fallback)));
    }
    if let Some(placement) = task.get("placement").filter(|value| !value.is_null()) {
        let mode = text(placement.get("mode"));
        if !mode.is_empty() {
            let prefix = if text(placement.get("requested")) == "current" && mode == "new" {
                "current overridden to "
            } else {
                ""
            };
            lines.push(format!(
                "placement: {prefix}{mode} ({})",
                text(placement.get("why"))
            ));
        }
    }
    if let Some(attempts) = task.get("attempts").and_then(Value::as_array) {
        if !attempts.is_empty() {
            let parts: Vec<String> = attempts
                .iter()
                .map(|attempt| {
                    let mut extra = String::new();
                    if attempt.get("limitHit").and_then(Value::as_bool).unwrap_or(false) {
                        extra.push_str(", limit");
                    }
                    if attempt.get("timedOut").and_then(Value::as_bool).unwrap_or(false) {
                        extra.push_str(", timed out");
                    }
                    format!(
                        "{} (exit {}{extra})",
                        text(attempt.get("executor")),
                        number(attempt.get("exitCode"))
                    )
                })
                .collect();
            lines.push(format!("attempts: {}", parts.join(" > ")));
        }
    }
    if let Some(result) = task.get("result").filter(|value| !value.is_null()) {
        let files = text(result.get("files"));
        lines.push(format!(
            "files:\n{}",
            if files.is_empty() { "(none)" } else { files }
        ));
        if let Some(acceptance) = result.get("acceptance").filter(|value| !value.is_null()) {
            let mut details = Vec::new();
            if acceptance.get("exitCode").is_some() {
                details.push(format!("exit {}", number(acceptance.get("exitCode"))));
            }
            let shell = text(acceptance.get("shell"));
            if !shell.is_empty() {
                details.push(shell.to_owned());
            }
            let passed = if acceptance.get("passed").and_then(Value::as_bool).unwrap_or(false) {
                "pass"
            } else {
                "FAIL"
            };
            lines.push(format!(
                "acceptance: {} -> {}{}",
                text(acceptance.get("cmd")),
                passed,
                if details.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", details.join(", "))
                }
            ));
            let hint = text(acceptance.get("hint"));
            if !hint.is_empty() {
                lines.push(format!("  hint: {hint}"));
            }
        }
        let report = text(result.get("report"));
        let start = report.char_indices().rev().nth(1500).map(|(index, _)| index);
        lines.push(format!("report:\n{}", start.map(|at| &report[at..]).unwrap_or(&report)));
    }
    lines.join("\n")
}

/// The `tasks` list row (`src/cli.ts:403-407`).
pub fn task_row(task: &Value, control: &str) -> String {
    let (executor, _, _) = attempt_line(task);
    let state = text(task.get("state"));
    let goal = text(task.get("brief").and_then(|b| b.get("goal")));
    let mut row = format!(
        "{}  {:<8}  {:<12}{}{}  {}",
        text(task.get("id")),
        state,
        executor,
        if detail(task).is_empty() { "" } else { "  " },
        detail(task),
        goal.chars().take(60).collect::<String>()
    );
    if let Some(fallback) = task.get("executorFallback").filter(|value| !value.is_null()) {
        row.push_str(&format!(
            "  (requested {}: {})",
            text(fallback.get("requested")),
            text(fallback.get("reason"))
        ));
    }
    if let Some(placement) = task.get("placement").filter(|value| !value.is_null()) {
        let mode = text(placement.get("mode"));
        if !mode.is_empty() {
            row.push_str(&format!("  {mode} ({})", text(placement.get("why"))));
        }
    }
    if !control.is_empty() {
        row.push_str(&format!("  {control}"));
    }
    row
}

/// `summarizeTask` (`src/tasks/api.ts:98-106`), preserving field order.
pub fn summarize_task(task: &Value) -> Value {
    use serde_json::Map;
    let mut out = Map::new();
    if let Some(source) = task.get("difficultySource").and_then(Value::as_str) {
        out.insert("difficulty".into(), task.get("difficulty").cloned().unwrap_or(Value::Null));
        out.insert("difficultySource".into(), json_str(source));
        if let Some(model) = task.get("model").filter(|v| !v.is_null()) {
            out.insert("model".into(), model.clone());
        }
    }
    if task.get("archived").and_then(Value::as_bool).unwrap_or(false) {
        out.insert("archived".into(), serde_json::Value::Bool(true));
        out.insert("archive_path".into(), task.get("archivePath").cloned().unwrap_or(Value::Null));
    }
    out.insert("task_id".into(), task.get("id").cloned().unwrap_or(Value::Null));
    out.insert("title".into(), task.get("title").cloned().unwrap_or(Value::Null));
    out.insert("goal".into(), task.get("brief").and_then(|b| b.get("goal")).cloned().unwrap_or(Value::Null));
    out.insert("state".into(), task.get("state").cloned().unwrap_or(Value::Null));
    out.insert("kind".into(), task.get("kind").cloned().unwrap_or(Value::Null));
    out.insert("requested_executor".into(), task.get("requestedExecutor").cloned().unwrap_or(Value::Null));
    if let Some(value) = task.get("executorFallback").filter(|v| !v.is_null()) {
        out.insert("executor_fallback".into(), value.clone());
    }
    out.insert("placement".into(), task.get("placement").cloned().unwrap_or(Value::Null));
    out.insert("queue".into(), task.get("queue").cloned().unwrap_or(Value::Null));
    if let Some(value) = task.get("stopPending").filter(|v| !v.is_null()) {
        out.insert("stop_pending".into(), value.clone());
    }
    let attempts: Vec<Value> = task
        .get("attempts")
        .and_then(Value::as_array)
        .map(|attempts| {
            attempts
                .iter()
                .map(|attempt| {
                    let mut row = serde_json::Map::new();
                    row.insert("executor".into(), attempt.get("executor").cloned().unwrap_or(Value::Null));
                    row.insert("model".into(), attempt.get("model").cloned().unwrap_or(Value::Null));
                    row.insert("account".into(), attempt.get("account").cloned().unwrap_or(Value::Null));
                    row.insert("exit_code".into(), attempt.get("exitCode").cloned().unwrap_or(Value::Null));
                    row.insert("limit_hit".into(), attempt.get("limitHit").cloned().unwrap_or(Value::Null));
                    row.insert("timed_out".into(), attempt.get("timedOut").cloned().unwrap_or(Value::Null));
                    row.insert("log".into(), attempt.get("log").cloned().unwrap_or(Value::Null));
                    Value::Object(row)
                })
                .collect()
        })
        .unwrap_or_default();
    out.insert("attempts".into(), Value::Array(attempts));
    if let Some(pending) = task.get("pendingAttempt").filter(|v| !v.is_null()) {
        let mut current = serde_json::Map::new();
        current.insert("executor".into(), task.get("executor").cloned().unwrap_or(Value::Null));
        current.insert("account".into(), pending.get("account").cloned().unwrap_or(Value::Null));
        current.insert("model".into(), pending.get("model").cloned().unwrap_or(Value::Null));
        current.insert("started_at".into(), task.get("attemptStartedAt").cloned().unwrap_or(Value::Null));
        out.insert("current_attempt".into(), Value::Object(current));
    }
    for (source, target) in [("question", "question"), ("reviewRequest", "reviewRequest")] {
        if let Some(value) = task.get(source).filter(|v| !v.is_null()) {
            out.insert(target.into(), value.clone());
        }
    }
    out.insert("result".into(), task.get("result").cloned().unwrap_or(Value::Null));
    out.insert("review".into(), task.get("review").cloned().unwrap_or(Value::Null));
    out.insert("resolved".into(), task.get("resolved").cloned().unwrap_or(Value::Null));
    Value::Object(out)
}

fn json_str(value: &str) -> Value {
    Value::String(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fallback_text_uses_the_seed_wording() {
        let fallback = json!({
            "requested": "codex", "executor": "claude-code", "reason": "quota"
        });
        assert_eq!(
            fallback_text(&fallback),
            "requested codex, ran on claude-code: quota"
        );
    }

    #[test]
    fn render_task_shows_id_state_and_goal() {
        let task = json!({
            "id": "t-1",
            "state": "done",
            "brief": {"goal": "fix things", "repo": "/repo"},
            "attempts": [{"executor": "codex", "exitCode": 0}],
            "result": {"files": "a.ts", "report": "ok", "exitCode": 0}
        });
        let rendered = render_task(&task);
        assert!(rendered.starts_with("t-1  done  executor: codex"));
        assert!(rendered.contains("goal: fix things"));
        assert!(rendered.contains("repo: /repo"));
        assert!(rendered.contains("attempts: codex (exit 0)"));
        assert!(rendered.contains("report:\nok"));
    }

    #[test]
    fn summarize_task_uses_the_protocol_field_names() {
        let task = json!({
            "id": "t-1",
            "title": "one",
            "brief": {"goal": "g"},
            "state": "done",
            "kind": "feature",
            "requestedExecutor": "codex",
            "attempts": []
        });
        let summary = summarize_task(&task);
        assert_eq!(summary.get("task_id"), Some(&json!("t-1")));
        assert_eq!(summary.get("requested_executor"), Some(&json!("codex")));
        assert_eq!(summary.get("placement"), Some(&Value::Null));
        assert!(summary.get("attempts").and_then(Value::as_array).is_some_and(Vec::is_empty));
    }
}
