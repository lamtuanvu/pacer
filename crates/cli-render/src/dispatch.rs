//! Text renderers for dispatch tree and preview (`src/commands/dispatch.ts:81-103`).

use serde_json::Value;

pub fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Null) | None => String::new(),
        Some(other) => crate::api::compact(other),
    }
}

fn number(value: Option<&Value>) -> String {
    match value {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "0".into(),
    }
}

/// The `tree` text format: two spaces per depth, then totals.
pub fn tree_text(result: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(nodes) = result.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            let depth = node
                .get("depth")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as usize;
            let mut line = format!(
                "{}{} {} {}",
                "  ".repeat(depth),
                text(node.get("taskId")),
                text(node.get("state")),
                text(node.get("title"))
            );
            if let Some(model) = node.get("model").and_then(Value::as_str)
                && !model.is_empty()
            {
                line.push_str(&format!(" [{model}]"));
            }
            lines.push(line);
        }
    }
    let totals = result.get("totals").unwrap_or(&Value::Null);
    lines.push(format!(
        "Total {}, running {}, queued {}",
        number(totals.get("tasks")),
        number(totals.get("running")),
        number(totals.get("queued"))
    ));
    lines.join("\n")
}

/// The `preview` text format (`src/commands/dispatch.ts:98-103`).
pub fn preview_text(preview: &Value) -> String {
    let engine = preview.get("engine").unwrap_or(&Value::Null);
    let mut lines = vec![format!(
        "Engine: {}@{} ({})",
        text(engine.get("id")),
        text(engine.get("version")),
        text(preview.get("validation"))
    )];
    let proposal = preview.get("proposal").unwrap_or(&Value::Null);
    if proposal.get("state").and_then(Value::as_str) == Some("ranked") {
        lines.push(format!("Step: {}", text(proposal.get("step"))));
        if let Some(choices) = proposal.get("choices").and_then(Value::as_array) {
            for (index, choice) in choices.iter().enumerate() {
                lines.push(format!(
                    "{}. {}: {}",
                    index + 1,
                    text(choice.get("id")),
                    text(choice.get("reason"))
                ));
            }
        }
    } else {
        let reason = proposal
            .get("reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
            .unwrap_or("Decision engine did not return a valid proposal");
        lines.push(format!(
            "{}: {}",
            text(preview.get("recommendedAction")),
            reason
        ));
    }
    if let Some(excluded) = preview.get("excluded").and_then(Value::as_array) {
        for item in excluded {
            lines.push(format!(
                "Excluded {}: {}",
                text(item.get("id")),
                text(item.get("reason"))
            ));
        }
    }
    if let Some(uncertainty) = preview.get("uncertainty").and_then(Value::as_array) {
        for item in uncertainty {
            lines.push(text(Some(item)));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tree_indents_by_depth_and_appends_totals() {
        let tree = json!({
            "nodes": [
                {"taskId": "t-1", "depth": 0, "state": "running", "title": "root"},
                {"taskId": "t-2", "depth": 1, "state": "done", "title": "child", "model": "local/q"}
            ],
            "totals": {"tasks": 2, "running": 1, "queued": 0}
        });
        assert_eq!(
            tree_text(&tree),
            "t-1 running root\n  t-2 done child [local/q]\nTotal 2, running 1, queued 0"
        );
    }

    #[test]
    fn preview_ranked_and_fallback() {
        let ranked = json!({
            "engine": {"id": "core", "version": "1"}, "validation": "ok",
            "proposal": {"state": "ranked", "step": "s", "choices": [{"id": "a", "reason": "r"}]},
            "excluded": [{"id": "b", "reason": "why"}], "uncertainty": ["maybe"]
        });
        assert_eq!(
            preview_text(&ranked),
            "Engine: core@1 (ok)\nStep: s\n1. a: r\nExcluded b: why\nmaybe"
        );
        let plain = json!({
            "engine": {"id": "core", "version": "1"}, "validation": "ok",
            "recommendedAction": "no-op", "proposal": {"reason": "quiet"},
            "excluded": [], "uncertainty": []
        });
        assert_eq!(preview_text(&plain), "Engine: core@1 (ok)\nno-op: quiet");
    }
}
