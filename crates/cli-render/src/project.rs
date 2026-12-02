//! Project strategy text (`src/commands/project-strategy.ts:9-12`).

use serde_json::Value;

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn format(view: &Value) -> String {
    let repo = view.get("repo").unwrap_or(&Value::Null);
    let mut lines = vec![format!(
        "{} ({}) · revision {}",
        text(repo.get("label")),
        text(repo.get("key")),
        text(view.get("rev"))
    )];
    match view.get("executors").and_then(Value::as_array) {
        Some(executors) if !executors.is_empty() => {
            for (index, executor) in executors.iter().enumerate() {
                lines.push(format!("{}. {}", index + 1, text(Some(executor))));
            }
        }
        _ => lines.push("Using global strategy".to_owned()),
    }
    lines.join("\n")
}

pub fn format_list(views: &[Value]) -> String {
    if views.is_empty() {
        return "No project overrides; repositories use the global strategy.".to_owned();
    }
    views.iter().map(format).collect::<Vec<_>>().join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_override_and_global() {
        let view = json!({
            "repo": {"key": "r", "label": "Repo"}, "rev": 2,
            "executors": ["cursor#cursor@local", "codex#codex@local"]
        });
        assert_eq!(
            format(&view),
            "Repo (r) · revision 2\n1. cursor#cursor@local\n2. codex#codex@local"
        );
        let global = json!({"repo": {"key": "r", "label": "Repo"}, "rev": 1, "executors": null});
        assert_eq!(
            format(&global),
            "Repo (r) · revision 1\nUsing global strategy"
        );
        assert_eq!(
            format_list(&[]),
            "No project overrides; repositories use the global strategy."
        );
        assert_eq!(
            format_list(&[view.clone(), global.clone()]),
            format(&view) + "\n\n" + &format(&global)
        );
    }
}
