//! Re-plan graph differences and finished-step protection (`src/workflow/replan.ts`).
use crate::{WorkflowError, schema::WorkflowDef};
use serde_json::{Value, json};

pub fn graph_diff(previous: &WorkflowDef, next: &WorkflowDef) -> Value {
    let mut added: Vec<_> = next
        .steps
        .keys()
        .filter(|id| !previous.steps.contains_key(*id))
        .cloned()
        .collect();
    let mut removed: Vec<_> = previous
        .steps
        .keys()
        .filter(|id| !next.steps.contains_key(*id))
        .cloned()
        .collect();
    let mut changed: Vec<_> = previous
        .steps
        .iter()
        .filter(|(id, step)| {
            next.steps
                .get(*id)
                .is_some_and(|s| serde_json::to_string(s).ok() != serde_json::to_string(step).ok())
        })
        .map(|(id, _)| id.clone())
        .collect();
    added.sort();
    removed.sort();
    changed.sort();
    json!({"added":added,"removed":removed,"changed":changed})
}
pub fn keep_finished(
    previous: &WorkflowDef,
    next: &WorkflowDef,
    finished: &[String],
) -> Vec<WorkflowError> {
    finished
        .iter()
        .filter(|id| previous.steps.contains_key(*id))
        .filter(|id| previous.steps.get(*id) != next.steps.get(*id))
        .map(|id| {
            WorkflowError::new(
                format!("steps.{id}"),
                format!("finished step '{id}' must be kept unchanged"),
            )
        })
        .collect()
}
pub fn summary(diff: &Value, failed: &str) -> String {
    let mut parts = vec![format!("Failed step: {failed}")];
    for (key, label) in [
        ("added", "Added"),
        ("removed", "Removed"),
        ("changed", "Changed"),
    ] {
        let ids: Vec<_> = diff[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !ids.is_empty() {
            parts.push(format!("{label}: {}", ids.join(", ")));
        }
    }
    if parts.len() == 1 {
        parts.push("No structural change yet.".into());
    }
    parts.join(". ")
}
