//! The task event payload (`taskData` in `src/link/pump.ts`), plus the FIX14 live attempt.
use crate::{PumpInputs, clip};
use serde_json::{Map, Value, json};

const GOAL_LIMIT: usize = 200;

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(_) => true,
    }
}

/// `visibleTaskState`: a running task with an unanswered question is shown as `needs_input`.
pub fn visible_state(task: &Value) -> &str {
    let state = text(task, "state").unwrap_or("");
    if state == "running"
        && task
            .get("question")
            .is_some_and(|q| q.is_object() && q.get("answer").is_none())
    {
        "needs_input"
    } else {
        state
    }
}

/// Settled states, including `needs_input` (`TERMINAL_STATES`).
pub fn is_terminal(state: &str) -> bool {
    matches!(
        state,
        "done" | "partial" | "failed" | "limit" | "stopped" | "needs_input"
    )
}

pub fn pid_alive(pid: i64) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let Some(pid) = rustix::process::Pid::from_raw(raw) else {
        return false;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        Err(error) => error == rustix::io::Errno::PERM,
    }
}

pub fn acceptance_state(task: &Value) -> &'static str {
    if let Some(acceptance) = task["result"].get("acceptance").filter(|a| truthy(Some(a))) {
        return if truthy(acceptance.get("passed")) {
            "passed"
        } else {
            "failed"
        };
    }
    if !truthy(task["brief"].get("acceptance")) {
        return "none";
    }
    if task["progress"]["phase"] == "testing" {
        "running"
    } else {
        "pending"
    }
}

fn first(values: &[&Value]) -> Value {
    values
        .iter()
        .find(|v| !v.is_null())
        .map_or(Value::Null, |v| (*v).clone())
}

/// FIX14: what a running task is doing now. `None` while the task is not running.
pub fn current_attempt(task: &Value, inputs: &dyn PumpInputs) -> Option<Value> {
    if task["state"] != "running" {
        return None;
    }
    let (account, model) = inputs.account_model(task);
    let session = first(&[
        &task["pendingAttempt"]["harnessSession"],
        &task["harnessSession"],
    ]);
    Some(json!({
        "executor": first(&[&task["executor"]]),
        "account": account,
        "model": model,
        "startedAt": first(&[&task["attemptStartedAt"], &task["pendingAttempt"]["startedAt"]]),
        "phase": first(&[&task["progress"]["phase"]]),
        "harnessSession": session,
    }))
}

pub fn task_data(task: &Value, inputs: &dyn PumpInputs) -> Value {
    let last = task["attempts"]
        .as_array()
        .and_then(|a| a.last())
        .cloned()
        .unwrap_or(Value::Null);
    let result = &task["result"];
    let (account, model) = inputs.account_model(task);
    let updated = [
        num(&task["createdAt"]),
        num(&last["startedAt"]),
        num(&last["endedAt"]),
        num(&task["attemptStartedAt"]),
        num(&task["reviewRequest"]["at"]),
        num(&task["stopPending"]["requestedAt"]),
        num(&task["question"]["at"]),
        num(&task["question"]["answeredAt"]),
    ]
    .into_iter()
    .fold(f64::MIN, f64::max);
    let mut d = Map::new();
    d.insert("id".into(), task["id"].clone());
    d.insert("title".into(), json!(inputs.title(task)));
    d.insert("state".into(), json!(visible_state(task)));
    d.insert(
        "goal".into(),
        json!(clip(text(&task["brief"], "goal").unwrap_or(""), GOAL_LIMIT)),
    );
    d.insert(
        "executor".into(),
        first(&[&result["executor"], &task["executor"], &last["executor"]]),
    );
    d.insert(
        "backend".into(),
        first(&[&result["backend"], &task["backend"]]),
    );
    d.insert(
        "worktree".into(),
        first(&[&result["worktree"], &task["worktree"]]),
    );
    d.insert("updatedAt".into(), pacer_store_number(updated));
    if let Some(account) = account {
        d.insert("account".into(), json!(account));
    }
    if let Some(model) = model {
        d.insert("model".into(), json!(model));
    }
    let placement = &task["placement"];
    if truthy(placement.get("mode")) && placement.get("why").is_some_and(|w| !w.is_null()) {
        d.insert(
            "placement".into(),
            json!({"mode": placement["mode"], "why": placement["why"]}),
        );
    }
    for key in ["question", "interactionMode", "conversation"] {
        if truthy(task.get(key)) {
            d.insert(key.into(), task[key].clone());
        }
    }
    d.insert("acceptanceState".into(), json!(acceptance_state(task)));
    for key in ["reviewRequest", "stopPending", "review", "resolved"] {
        if truthy(task.get(key)) {
            d.insert(key.into(), task[key].clone());
        }
    }
    if truthy(task.get("dismissed")) {
        d.insert("dismissed".into(), json!(true));
    }
    for key in ["retryOf", "retriedBy"] {
        if truthy(task.get(key)) {
            d.insert(key.into(), task[key].clone());
        }
    }
    if truthy(result.get("brokenReason")) {
        d.insert("brokenExecutor".into(), result["brokenExecutor"].clone());
        d.insert("brokenReason".into(), result["brokenReason"].clone());
    }
    if truthy(task.get("attemptStartedAt")) {
        d.insert("attemptStartedAt".into(), task["attemptStartedAt"].clone());
    }
    let open = matches!(text(task, "state"), Some("running" | "queued"));
    if open && truthy(task.get("progress")) {
        let p = &task["progress"];
        let mut progress = Map::new();
        for key in ["phase", "lastOutputAt", "files", "commits", "logBytes"] {
            if let Some(v) = p.get(key) {
                progress.insert(key.into(), v.clone());
            }
        }
        d.insert("progress".into(), Value::Object(progress));
    }
    if open {
        let alive = task["runnerPid"]
            .as_i64()
            .is_some_and(|pid| pid != 0 && pid_alive(pid));
        d.insert("runnerAlive".into(), json!(alive));
    }
    if let Some(attempt) = current_attempt(task, inputs) {
        d.insert("currentAttempt".into(), attempt);
    }
    for key in ["diagnosticCheck", "diagnosticRecheck"] {
        if truthy(task.get(key)) {
            d.insert(key.into(), task[key].clone());
        }
    }
    Value::Object(d)
}

/// JavaScript number text: whole values print without a fraction.
fn pacer_store_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        json!(value)
    }
}
