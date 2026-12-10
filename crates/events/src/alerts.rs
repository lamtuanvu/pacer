//! Alerts the pump raises (R60): a task's first terminal state, broken executors, quota
//! changes, saved strategies, and the activity line that goes with a settled task.
use crate::{PumpInputs, StrategyFile, executor_name, short_goal};
use pacer_foundation::{Ctx, fsutil};
use pacer_store::append_activity;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// A quota alert for the same provider and verdict waits this long (30 min).
pub const QUOTA_GUARD_S: f64 = 1800.0;
/// A task that finished `done` alerts only when it ran at least this long (10 min) or came
/// from the panel; a failure always alerts.
pub const DONE_ALERT_AFTER_S: f64 = 600.0;

fn alert(data: Value) -> Value {
    json!({"type":"alert","data":data})
}
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        json!(value)
    }
}

/// The activity line for a task that settled this tick (`stopped` only with an exit receipt).
pub fn settled_activity(ctx: &Ctx, inputs: &dyn PumpInputs, task: &Value, data: &Value) {
    let state = data["state"].as_str().unwrap_or("");
    let name = executor_name(data["executor"].as_str());
    let title = data["title"].as_str().unwrap_or("");
    let (level, text) = match state {
        "stopped"
            if task.get("executorProvider").is_some_and(|v| !v.is_null())
                && task
                    .get("executorExitReceipt")
                    .is_some_and(|v| !v.is_null()) =>
        {
            ("info", format!("Stopped “{title}”"))
        }
        "stopped" => return,
        "done" => ("info", format!("{name} finished “{title}”")),
        _ => ("warn", format!("{name} failed “{title}”")),
    };
    let mut line = json!({"kind":"task_settled","level":level,"text":text,"taskId":data["id"]});
    if let Some(repo) = inputs.repo_key(ctx, task) {
        line["repo"] = json!(repo);
    }
    if let Some(executor) = data["executor"].as_str() {
        line["executor"] = json!(executor);
    }
    if state != "stopped"
        && let Some(host) = task["run"]["host"].as_str().filter(|h| !h.is_empty())
    {
        line["host"] = json!(host);
    }
    let _ = append_activity(ctx, line);
}

/// `task-<id>` and `broken-<executor>-<id>` for a task that settled this tick.
pub fn settled_alerts(ctx: &Ctx, task: &Value, data: &Value, next: Option<&str>) -> Vec<Value> {
    let mut out = Vec::new();
    let state = data["state"].as_str().unwrap_or("");
    let kind = if state == "done" { "done" } else { "failed" };
    let name = executor_name(data["executor"].as_str());
    let goal = data["goal"].as_str().unwrap_or("");
    let last_ended = task["attempts"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|a| a["endedAt"].as_f64())
        .unwrap_or(ctx.now);
    let from_panel = task["fromPanel"] == true;
    if kind != "done"
        || from_panel
        || last_ended - task["createdAt"].as_f64().unwrap_or(0.0) > DONE_ALERT_AFTER_S
    {
        let mut notification = Map::new();
        notification.insert("kind".into(), json!(kind));
        notification.insert("fromPanel".into(), json!(from_panel));
        if let Some(executor) = data["executor"].as_str() {
            notification.insert("executor".into(), json!(executor));
        }
        notification.insert("goal".into(), json!(goal));
        if let Some(next) = next {
            notification.insert("nextExecutor".into(), json!(next));
        }
        let advice = if kind == "done" {
            "Nothing to do.".to_owned()
        } else if let Some(next) = next {
            format!(
                "Open the pacer panel to retry on {}.",
                executor_name(Some(next))
            )
        } else {
            "Open the pacer panel to retry.".to_owned()
        };
        out.push(alert(json!({
            "key": format!("task-{}", data["id"].as_str().unwrap_or("")),
            "level": if kind == "failed" {"warn"} else {"info"},
            "title": format!("Task {kind} on {name}"),
            "body": format!("{}\n{advice}", short_goal(goal)),
            "at": number(ctx.now),
            "notification": notification,
        })));
    }
    if let Some(broken) = task["attempts"].as_array().and_then(|a| {
        a.iter()
            .find(|a| a["brokenReason"].as_str().is_some_and(|s| !s.is_empty()))
    }) {
        let executor = broken["executor"].as_str();
        let moved = data["executor"].as_str().filter(|e| Some(*e) != executor);
        let mut notification = Map::new();
        notification.insert("kind".into(), json!("broken"));
        if let Some(e) = executor {
            notification.insert("executor".into(), json!(e));
        }
        notification.insert("goal".into(), json!(goal));
        if let Some(moved) = moved {
            notification.insert("nextExecutor".into(), json!(moved));
        }
        out.push(alert(json!({
            "key": format!("broken-{}-{}", executor.unwrap_or("undefined"), data["id"].as_str().unwrap_or("")),
            "level": "warn",
            "title": format!("{} isn't starting", executor_name(executor)),
            "body": format!("{}\n{}", short_goal(goal), match moved {
                Some(m) => format!("Moved to {} automatically.", executor_name(Some(m))),
                None => "Open the pacer panel to retry.".into(),
            }),
            "at": number(ctx.now),
            "notification": notification,
        })));
    }
    out
}

/// Quota alerts on a verdict that newly became EXHAUSTED or NEAR_LIMIT. `seen` is
/// `link/quota-alerts.json`; the caller writes it back after the alerts were published.
pub fn quota_alerts(
    ctx: &Ctx,
    budget: &Value,
    latest: &Value,
    seen: &mut BTreeMap<String, f64>,
) -> (Vec<Value>, bool) {
    let mut out = Vec::new();
    let mut changed = false;
    for p in budget["providers"].as_array().into_iter().flatten() {
        let verdict = p["verdict"].as_str().unwrap_or("");
        let id = p["id"].as_str().unwrap_or("");
        let previous = latest["budget"]["providers"]
            .as_array()
            .and_then(|l| l.iter().find(|x| x["id"] == id));
        let key = format!("quota-{id}-{verdict}");
        let Some(previous) = previous else { continue };
        let before = previous["verdict"].as_str().unwrap_or("");
        if !["EXHAUSTED", "NEAR_LIMIT"].contains(&verdict)
            || before == "UNKNOWN"
            || before == verdict
            || ctx.now - seen.get(&key).copied().unwrap_or(f64::NEG_INFINITY) < QUOTA_GUARD_S
        {
            continue;
        }
        seen.insert(key.clone(), ctx.now);
        changed = true;
        let near = verdict == "NEAR_LIMIT";
        let mut notification = Map::new();
        notification.insert("kind".into(), json!("quota"));
        notification.insert("near".into(), json!(near));
        notification.insert("executor".into(), json!(id));
        if let Some(resets) = p["resetsAt"].as_f64().filter(|r| *r != 0.0) {
            notification.insert("resetsAt".into(), number(resets));
        }
        out.push(alert(json!({
            "key": key, "level": "warn",
            "title": format!("{} {}", executor_name(Some(id)), if near {"is near its limit"} else {"is out of quota"}),
            "body": "Nothing to do.", "at": number(ctx.now), "notification": notification,
        })));
    }
    (out, changed)
}

fn fingerprint(file: &StrategyFile) -> String {
    let mut hash = Sha256::new();
    hash.update(format!("{}\0{}", file.revision, file.yaml));
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn created_by(yaml: &str) -> String {
    yaml.find("# created by ")
        .and_then(|i| {
            let rest = &yaml[i + "# created by ".len()..];
            rest.find(" on ").map(|end| rest[..end].to_owned())
        })
        .filter(|who| !who.contains('\n'))
        .unwrap_or_else(|| "agent".into())
}

/// New or changed strategy files since the last pass. Returns the alerts and the fingerprint
/// map to store in `link/strategy-seen.json` once they were published. The first pass only
/// records a baseline, and `default` never alerts.
pub fn strategy_alerts(ctx: &Ctx, files: &[StrategyFile]) -> (Vec<Value>, Value, Option<Value>) {
    let path = ctx.pacer_home.join("link/strategy-seen.json");
    let previous: Option<Value> = fsutil::read_json(&path);
    let seen: Option<Map<String, Value>> = match &previous {
        Some(Value::Array(names)) => Some(
            names
                .iter()
                .filter_map(Value::as_str)
                .map(|n| (n.to_owned(), Value::Null))
                .collect(),
        ),
        Some(Value::Object(map)) => Some(map.clone()),
        _ => None,
    };
    let mut next = Map::new();
    let mut out = Vec::new();
    for file in files {
        let print = fingerprint(file);
        next.insert(file.name.clone(), json!(print));
        let known = seen.as_ref().and_then(|s| s.get(&file.name));
        if file.name == "default"
            || seen.is_none()
            || known.is_some_and(|k| k.is_null() || k.as_str() == Some(print.as_str()))
        {
            continue;
        }
        out.push(alert(json!({
            "key": format!("strategySaved-{}", file.name), "level": "info",
            "title": if known.is_some() { format!("Strategy \"{}\" updated", file.name) }
                     else { format!("New strategy \"{}\" saved", file.name) },
            "body": format!("{} · by {}", file.summary, created_by(&file.yaml)),
            "at": number(ctx.now),
        })));
    }
    (out, Value::Object(next), previous)
}
