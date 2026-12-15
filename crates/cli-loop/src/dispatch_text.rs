//! The text `pacer dispatch preview` and `pacer dispatch tree` print.
use crate::common::{text, truthy};
use serde_json::Value;

/// A template literal's spelling of a JSON value: strings as they are, a missing value as
/// `undefined`.
fn js(value: &Value) -> String {
    match value {
        Value::Null => "undefined".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < 9e15)
            .map_or_else(|| n.to_string(), |f| (f as i64).to_string()),
        other => other.to_string(),
    }
}

/// The preview as the TypeScript CLI printed it: the engine, the ranked choices or the reason
/// there are none, then what was excluded and what is uncertain.
pub(crate) fn preview_text(preview: &Value) -> String {
    let engine = &preview["engine"];
    let mut lines = vec![format!(
        "Engine: {}@{} ({})",
        js(&engine["id"]),
        js(&engine["version"]),
        js(&preview["validation"])
    )];
    let proposal = &preview["proposal"];
    if proposal["state"] == "ranked" {
        lines.push(format!("Step: {}", js(&proposal["step"])));
        for (i, choice) in proposal["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            lines.push(format!(
                "{}. {}: {}",
                i + 1,
                js(&choice["id"]),
                js(&choice["reason"])
            ));
        }
    } else {
        let reason = match proposal.get("reason") {
            Some(reason) if !reason.is_null() => js(reason),
            _ => "Decision engine did not return a valid proposal".into(),
        };
        lines.push(format!("{}: {reason}", js(&preview["recommendedAction"])));
    }
    for excluded in preview["excluded"].as_array().into_iter().flatten() {
        lines.push(format!(
            "Excluded {}: {}",
            js(&excluded["id"]),
            js(&excluded["reason"])
        ));
    }
    lines.extend(
        preview["uncertainty"]
            .as_array()
            .into_iter()
            .flatten()
            .map(js),
    );
    lines.join("\n")
}

/// The work tree, one indented line per step, then the totals.
pub(crate) fn tree_text(tree: &Value) -> String {
    let mut lines: Vec<String> = tree["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|node| {
            let depth = node["depth"].as_u64().unwrap_or(0) as usize;
            let model = if truthy(&node["model"]) {
                format!(" [{}]", js(&node["model"]))
            } else {
                String::new()
            };
            format!(
                "{}{} {} {}{model}",
                "  ".repeat(depth),
                text(&node["taskId"]),
                text(&node["state"]),
                js(&node["title"])
            )
        })
        .collect();
    let totals = &tree["totals"];
    lines.push(format!(
        "Total {}, running {}, queued {}",
        js(&totals["tasks"]),
        js(&totals["running"]),
        js(&totals["queued"])
    ));
    lines.join("\n")
}
