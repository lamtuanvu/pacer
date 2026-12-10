//! FIX13 stalled work and FIX14 phase events.
//!
//! A running delegated task that has shown no output and no worktree change for
//! `execution.no_progress_min` is stalled: its task event carries `progress.phase = "stalled"`
//! (and the same phase in `currentAttempt`), and the attention pass raises a `stalled` item that
//! notifies at the default level. A task waiting on a question is not stalled: its visible state
//! is `needs_input`. Phase changes reach clients as ordinary task events; the pump coalesces
//! changes that only touch `progress` or `currentAttempt` to one per second.
use crate::task_data::visible_state;
use serde_json::{Value, json};

fn at(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

/// The time of the task's last progress, when it is stalled at `now`.
pub fn stalled_since(task: &Value, no_progress_s: f64, now: f64) -> Option<f64> {
    if task["state"] != "running"
        || visible_state(task) != "running"
        || task["interactionMode"] == "conversation"
        || task.get("stopPending").is_some_and(|s| !s.is_null())
        || !(no_progress_s.is_finite() && no_progress_s > 0.0)
    {
        return None;
    }
    let started = [
        at(&task["attemptStartedAt"]),
        at(&task["attempts"]
            .as_array()
            .and_then(|a| a.last().cloned())
            .unwrap_or(Value::Null)["startedAt"]),
        at(&task["createdAt"]),
    ]
    .into_iter()
    .find(|t| *t > 0.0)
    .unwrap_or(0.0);
    let last = started
        .max(at(&task["progress"]["lastOutputAt"]))
        .max(at(&task["progress"]["lastChangeAt"]));
    (now - last >= no_progress_s).then_some(last)
}

/// Marks a task event payload as stalled.
pub fn mark_stalled(data: &mut Value) {
    if data.get("progress").is_some_and(Value::is_object) {
        data["progress"]["phase"] = json!("stalled");
    } else {
        data["progress"] =
            json!({"phase":"stalled","lastOutputAt":null,"files":0,"commits":0,"logBytes":0});
    }
    if data.get("currentAttempt").is_some_and(Value::is_object) {
        data["currentAttempt"]["phase"] = json!("stalled");
    }
}

/// True when two payloads differ only in the live-progress keys, which the pump coalesces.
pub fn only_progress_differs(prev: &Value, next: &Value) -> bool {
    let (Some(a), Some(b)) = (prev.as_object(), next.as_object()) else {
        return false;
    };
    let skip = |key: &String| key == "progress" || key == "currentAttempt";
    a.keys()
        .chain(b.keys())
        .filter(|key| !skip(key))
        .all(|key| a.get(key) == b.get(key))
}

/// The attention item for a stalled task (`stalled:<id>`), built like the rules do for a
/// liveness stall, but notifying at the default level (FIX13).
pub fn stalled_item(data: &Value, repo: &Value, since: f64, now: f64) -> Value {
    let id = data["id"].as_str().unwrap_or("");
    let minutes = (((now - since) / 60.0).floor()).max(1.0) as i64;
    let mut item = json!({
        "id": format!("stalled:{id}"), "kind": "stalled", "severity": "blocked",
        "repo": repo, "title": data["goal"], "detail": format!("No progress for {minutes} min"),
        "raisedAt": since, "since": since,
        "actions": [{"label":"Open task","op":"ui.open","params":{"view":"task","id":id}}],
        "notify": "important", "taskId": id,
    });
    if let Some(executor) = data["executor"].as_str() {
        item["executor"] = json!(executor);
    }
    item
}
