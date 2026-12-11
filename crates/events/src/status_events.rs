//! Status-derived pump output: the budget block, mode changes and the activity lines the
//! status mirror writes (`toBudget`, `statusActivity` and the mode part of `pumpOnce`).
use crate::{clip, executor_name};
use pacer_foundation::{Ctx, fsutil};
use pacer_store::append_activity;
use serde_json::{Map, Value, json};
use std::io;

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}
fn n(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        json!(value)
    }
}
fn num_or_null(v: Option<f64>) -> Value {
    v.map_or(Value::Null, number)
}
fn legacy_verdict(verdict: &str) -> &str {
    if verdict == "UNMETERED" {
        "OK"
    } else {
        verdict
    }
}
fn title_case(mode: &str) -> String {
    let mut chars = mode.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// `toBudget`: the protocol 2 budget block.
pub fn budget(status: &Value) -> Value {
    let providers: Vec<Value> = status["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .map(|p| {
            let mut row = Map::new();
            row.insert("id".into(), p["id"].clone());
            if let Some(agent) = p.get("agent").filter(|a| !a.is_null()) {
                row.insert("agent".into(), agent.clone());
                row.insert("account".into(), p["account"].clone());
                if let Some(reason) = s(p, "unavailableReason") {
                    row.insert("unavailableReason".into(), json!(reason));
                }
            }
            row.insert(
                "verdict".into(),
                json!(legacy_verdict(p["verdict"].as_str().unwrap_or("UNKNOWN"))),
            );
            let binding = &p["binding"];
            row.insert("usedPct".into(), num_or_null(n(&binding["usedPct"])));
            row.insert(
                "pacePct".into(),
                num_or_null(n(&binding["pace"]).map(|pace| (pace * 10.0).round() / 10.0)),
            );
            row.insert("resetsAt".into(), num_or_null(n(&binding["resetsAt"])));
            row.insert(
                "window".into(),
                binding
                    .get("name")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            row.insert(
                "stale".into(),
                p.get("stale").cloned().unwrap_or(Value::Null),
            );
            if let Some(reason) = s(p, "brokenReason") {
                row.insert("brokenReason".into(), json!(reason));
            }
            if let Some(reason) = s(p, "blockedReason") {
                row.insert("blockedReason".into(), json!(reason));
                row.insert("blockedUntil".into(), p["blockedUntil"].clone());
            }
            Value::Object(row)
        })
        .collect();
    let ranked: Vec<Value> = status["executors"]["ranked"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .map(|r| {
            json!({"id": r["id"], "verdict": legacy_verdict(r["verdict"].as_str().unwrap_or("UNKNOWN"))})
        })
        .collect();
    json!({
        "generatedAt": status["generatedAt"],
        "strategy": status["strategy"],
        "planner": status["planner"],
        "mode": status["mode"],
        "providers": providers,
        "ranked": ranked,
    })
}

/// Change detection: everything except `generatedAt`.
pub fn budget_key(budget: &Value) -> String {
    if budget.is_null() {
        return String::new();
    }
    let mut copy = budget.clone();
    copy["generatedAt"] = json!(0);
    copy.to_string()
}

/// The `mode` event (and the alert, when the mode changed from a known one).
pub fn mode_events(ctx: &Ctx, budget: &Value, latest: &Value) -> Vec<Value> {
    let previous = latest["mode"]["mode"].as_str();
    let mode = budget["mode"].as_str().unwrap_or("");
    if previous == Some(mode) {
        return vec![];
    }
    let strategy = budget["strategy"].as_str().unwrap_or("");
    let mut out = vec![json!({"type":"mode","data":{
        "mode": mode, "previous": previous, "strategy": strategy, "at": number(ctx.now)}})];
    if let Some(previous) = previous {
        out.push(json!({"type":"alert","data":{
            "key":"mode","level": if mode == "emergency" {"warn"} else {"info"},
            "title": format!("Budget mode changed to {mode}"),
            "body": format!("{previous} -> {mode} (strategy {strategy})"),
            "at": number(ctx.now)}}));
    }
    out
}

/// `status-error`: raised once per distinct message.
pub fn status_error(ctx: &Ctx, latest: &Value, error: &str) -> Option<Value> {
    let body = clip(error, 1000);
    let prev = latest["alerts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["key"] == "status-error");
    if prev.and_then(|a| a["body"].as_str()) == Some(body.as_str()) {
        return None;
    }
    Some(
        json!({"type":"alert","data":{"key":"status-error","level":"error",
        "title":"Status could not be refreshed","body":body,"error":body,"at":number(ctx.now)}}),
    )
}

/// The activity line when a `mode.hold` ran out, once per hold.
pub fn mode_hold_ended(ctx: &Ctx, status: &Value) -> io::Result<()> {
    let hold: Option<Value> = fsutil::read_json(&ctx.pacer_home.join("state/mode-hold.json"));
    let Some(until) = hold.as_ref().and_then(|h| h["until"].as_f64()) else {
        return Ok(());
    };
    let ended = ctx.pacer_home.join("state/mode-hold-ended.json");
    if until > ctx.now || fsutil::read_json::<f64>(&ended) == Some(until) {
        return Ok(());
    }
    let mode = title_case(status["mode"].as_str().unwrap_or(""));
    append_activity(
        ctx,
        json!({"kind":"mode","level":"info","text":format!("Mode hold ended · back to {mode}")}),
    )?;
    fsutil::write_json_atomic(&ended, &until)
}

fn words(text: &str) -> String {
    text.to_lowercase().replace('_', " ")
}

/// `statusActivity`: mode, executor and account state changes, and refreshed budgets, written
/// to the activity log and mirrored in `state/activity-status.json`.
pub fn status_activity(ctx: &Ctx, status: &Value) -> io::Result<()> {
    let path = ctx.pacer_home.join("state/activity-status.json");
    let prior: Option<Value> = fsutil::read_json(&path);
    let prev = prior
        .clone()
        .unwrap_or_else(|| json!({"executors":{},"accounts":{},"refreshed":{}}));
    let mode = status["mode"].as_str().unwrap_or("");
    let mut executors = Map::new();
    let mut accounts = Map::new();
    let mut refreshed_map = prev["refreshed"].as_object().cloned().unwrap_or_default();
    if let Some(before) = prev["mode"].as_str()
        && before != mode
    {
        let reason = match mode {
            "relaxed" => "planner behind pace",
            "strict" => "planner ahead of pace",
            "emergency" => "planner out of quota",
            _ => "planner on pace",
        };
        append_activity(
            ctx,
            json!({"kind":"mode",
            "level": if mode == "emergency" {"warn"} else {"info"},
            "text": format!("Mode {} → {} · {reason}", title_case(before), title_case(mode))}),
        )?;
    }
    let providers = status["providers"].as_array().cloned().unwrap_or_default();
    for p in &providers {
        let id = p["id"].as_str().unwrap_or("");
        let truthy = |k: &str| s(p, k).is_some();
        let (state, reason) = if truthy("blockedReason") {
            ("blocked", s(p, "blockedReason").unwrap_or("").to_owned())
        } else if truthy("brokenReason") {
            ("broken", s(p, "brokenReason").unwrap_or("").to_owned())
        } else if truthy("unavailableReason") || p["installed"] == false {
            (
                "down",
                s(p, "unavailableReason")
                    .unwrap_or("not installed")
                    .to_owned(),
            )
        } else if p["verdict"] == "EXHAUSTED" {
            ("exhausted", words("EXHAUSTED"))
        } else {
            ("ok", words(p["verdict"].as_str().unwrap_or("")))
        };
        executors.insert(id.to_owned(), json!(state));
        if let Some(before) = prev["executors"][id].as_str()
            && before != state
        {
            append_activity(
                ctx,
                json!({"kind":"executor_state",
                "level": if state == "ok" {"info"} else {"warn"}, "executor": id,
                "text": format!("{} marked {state} · {reason}", executor_name(Some(id)))}),
            )?;
        }
    }
    let list: Vec<Value> = match status["accounts"].as_array() {
        Some(list) => list.clone(),
        None => {
            let mut seen: Vec<Value> = Vec::new();
            for p in &providers {
                let name = p["account"].as_str().or(p["id"].as_str()).unwrap_or("");
                if seen.iter().any(|a| a["name"] == name) {
                    continue;
                }
                seen.push(json!({"name":name,"runners":[p["id"]],"verdict":p["verdict"],
                    "usedPct":p["binding"].get("usedPct").cloned().unwrap_or(Value::Null),
                    "capturedAt": if p["binding"].is_null() {Value::Null} else {status["generatedAt"].clone()}}));
            }
            seen
        }
    };
    let mut refreshed: Vec<Value> = Vec::new();
    for a in &list {
        let name = a["name"].as_str().unwrap_or("");
        let verdict = a["verdict"].as_str().unwrap_or("");
        accounts.insert(name.to_owned(), json!(verdict));
        let runner = a["runners"].get(0).and_then(Value::as_str);
        if let Some(before) = prev["accounts"][name].as_str()
            && before != verdict
        {
            append_activity(
                ctx,
                json!({"kind":"account_state",
                "level": if verdict == "EXHAUSTED" || verdict == "UNKNOWN" {"warn"} else {"info"},
                "text": format!("{} marked {} · account budget changed", executor_name(runner), words(verdict))}),
            )?;
        }
        let last = prev["refreshed"].get(name).filter(|v| !v.is_null());
        if let Some(captured) = n(&a["capturedAt"])
            && (last.is_none()
                || captured
                    > last
                        .and_then(|l| l["capturedAt"].as_f64())
                        .unwrap_or(f64::MIN)
                    && ctx.now - last.and_then(|l| l["loggedAt"].as_f64()).unwrap_or(0.0) >= 900.0)
        {
            refreshed.push(a.clone());
            refreshed_map.insert(
                name.to_owned(),
                json!({"capturedAt": number(captured), "loggedAt": number(ctx.now)}),
            );
        }
    }
    if !refreshed.is_empty() {
        let planner = status["planner"].as_str().unwrap_or("");
        let planner_account = list.iter().find(|a| {
            a["runners"]
                .as_array()
                .is_some_and(|r| r.iter().any(|x| x == planner))
        });
        let planner_provider = providers.iter().find(|p| p["id"] == planner);
        let planner_pct = planner_account
            .and_then(|a| n(&a["usedPct"]))
            .or_else(|| planner_provider.and_then(|p| n(&p["binding"]["usedPct"])));
        let mut parts: Vec<String> = planner_pct
            .map(|pct| format!("planner {}%", pct.round() as i64))
            .into_iter()
            .collect();
        for a in &refreshed {
            let is_planner = planner_account.is_some_and(|p| p["name"] == a["name"]);
            let runner = a["runners"].get(0).and_then(Value::as_str);
            if !is_planner
                && a["runners"].as_array().is_some_and(|r| !r.is_empty())
                && let Some(pct) = n(&a["usedPct"])
            {
                parts.push(format!("{} {}%", executor_name(runner), pct.round() as i64));
            }
        }
        if !parts.is_empty() {
            append_activity(
                ctx,
                json!({"kind":"budget_refreshed","level":"info",
                "text": format!("Budgets refreshed · {}", parts.join(" · "))}),
            )?;
        }
    }
    let next = json!({"mode": mode, "executors": executors, "accounts": accounts, "refreshed": refreshed_map});
    if prior.as_ref().map(Value::to_string) != Some(next.to_string()) {
        fsutil::write_json_atomic(&path, &next)?;
    }
    Ok(())
}
