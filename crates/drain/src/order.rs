//! Launch order (R30, FIX11): priority first, then age, then id. The queue positions people
//! see are the same order.
use super::error::DrainError;
use pacer_lifecycle::AdmissionState;
use pacer_store::{StoreError, TaskFilter};
use serde_json::{Value, json};
use std::cmp::Ordering;

/// A queued task with the priority its work node gives it.
pub(super) struct Queued {
    pub task: Value,
    pub priority: f64,
}

fn compare(a: &Queued, b: &Queued) -> Ordering {
    b.priority
        .total_cmp(&a.priority)
        .then_with(|| {
            a.task["createdAt"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&b.task["createdAt"].as_f64().unwrap_or(0.0))
        })
        .then_with(|| a.task["id"].as_str().cmp(&b.task["id"].as_str()))
}

/// Every queued task, in launch order. A task admission just created has no `queue` entry yet
/// (the TypeScript delegate started its runner directly); with no runner of its own it is the
/// drain's to start, so it counts as waiting.
pub(super) fn queued(state: &mut AdmissionState) -> Result<Vec<Queued>, DrainError> {
    let waiting = state.tasks.list(&TaskFilter {
        states: Some(&["queued"]),
        ..Default::default()
    })?;
    let mut out = Vec::with_capacity(waiting.len());
    for task in waiting {
        // A chat (`session.create`) is started and followed by the session operations.
        if task["interactionMode"] == "conversation" && task["interactive"] != true {
            continue;
        }
        let priority = state
            .work(task["id"].as_str().unwrap_or(""))?
            .and_then(|w| w["options"]["priority"].as_f64())
            .unwrap_or(0.0);
        out.push(Queued { task, priority });
    }
    out.sort_by(compare);
    Ok(out)
}

/// Writes `queue.position` for every task still waiting with a `queue` entry, in launch order
/// (FIX11). A position that is already right writes nothing, and a task that left the queue
/// meanwhile is left alone.
pub(super) fn refresh_positions(state: &mut AdmissionState, now: f64) -> Result<(), DrainError> {
    let waiting: Vec<_> = queued(state)?
        .into_iter()
        .filter(|q| q.task.get("queue").is_some())
        .collect();
    for (index, entry) in waiting.iter().enumerate() {
        let position = json!(index + 1);
        match state
            .tasks
            .update_current(entry.task["id"].as_str().unwrap_or(""), now, |current| {
                if current["state"] != "queued" || current.get("queue").is_none() {
                    return Err(StoreError::Unchanged);
                }
                current["queue"]["position"] = position;
                Ok(())
            }) {
            Ok(_)
            | Err(StoreError::Conflict | StoreError::Unchanged | StoreError::UnknownTask(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn entry(id: &str, priority: f64, created: f64) -> Queued {
        Queued {
            task: json!({"id": id, "createdAt": created}),
            priority,
        }
    }

    #[test]
    fn priority_then_age_then_id() {
        let mut list = [
            entry("c", 0.0, 1.0),
            entry("b", 0.0, 1.0),
            entry("old", 0.0, 0.5),
            entry("urgent", 5.0, 9.0),
        ];
        list.sort_by(compare);
        let ids: Vec<_> = list
            .iter()
            .map(|q| q.task["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["urgent", "old", "b", "c"]);
    }
}
