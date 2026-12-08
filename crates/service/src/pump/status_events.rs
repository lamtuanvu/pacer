//! Status-derived pump events: mode/budget transitions, mode-hold expiry,
//! the status-activity mirror and status-error alerts.
//!
//! Ported from `statusActivity`, the mode/budget block of `pumpOnce` and
//! `toBudget`/`budgetKey` (`src/link/pump.ts:98-144,274-288`, `src/link/budget.ts`).

use super::entities::{clip, number, text};
use pacer_foundation::{Ctx, fsutil};
use pacer_store::activity::append_activity;
use serde_json::{Value, json};
use std::{fs, io};

fn mode_name(mode: &str) -> String {
    let mut chars = mode.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn legacy_verdict(verdict: &str) -> &str {
    if verdict == "UNMETERED" {
        "OK"
    } else {
        verdict
    }
}

fn finite(value: Option<f64>) -> Value {
    value.map_or(Value::Null, |v| json!(v))
}

fn optional_string(value: Option<&str>) -> Value {
    value
        .filter(|s| !s.is_empty())
        .map_or(Value::Null, |s| json!(s))
}

/// Port of `toBudget` (`src/link/budget.ts:5-8`).
pub fn budget_from_status(status: &Value) -> Value {
    let providers = status["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .map(|p| {
            let verdict = text(p, "verdict").unwrap_or("UNKNOWN");
            let mut row = json!({"id": text(p, "id").unwrap_or("")});
            let agent = text(p, "agent");
            let account = text(p, "account");
            if agent.is_some() && account.is_some() {
                row["agent"] = json!(agent.unwrap_or(""));
                row["account"] = json!(account.unwrap_or(""));
                if let Some(reason) = text(p, "unavailableReason").filter(|s| !s.is_empty()) {
                    row["unavailableReason"] = json!(reason);
                }
            }
            row["verdict"] = json!(legacy_verdict(verdict));
            row["usedPct"] = finite(p.pointer("/binding/usedPct").and_then(Value::as_f64));
            row["pacePct"] = finite(
                p.pointer("/binding/pace")
                    .and_then(Value::as_f64)
                    .map(|pace| (pace * 10.0).round() / 10.0),
            );
            row["resetsAt"] = finite(p.pointer("/binding/resetsAt").and_then(Value::as_f64));
            row["window"] =
                optional_string(text(p, "binding").and_then(|_| text(&p["binding"], "name")));
            row["stale"] = json!(p.get("stale") == Some(&Value::Bool(true)));
            if let Some(reason) = text(p, "brokenReason").filter(|s| !s.is_empty()) {
                row["brokenReason"] = json!(reason);
            }
            if let Some(reason) = text(p, "blockedReason").filter(|s| !s.is_empty()) {
                row["blockedReason"] = json!(reason);
                row["blockedUntil"] = finite(number(p, "blockedUntil"));
            }
            row
        })
        .collect::<Vec<_>>();
    let ranked = status["executors"]["ranked"]
        .as_array()
        .into_iter()
        .flatten()
        .take(32)
        .map(|r| {
            json!({
                "id": text(r, "id").unwrap_or(""),
                "verdict": legacy_verdict(text(r, "verdict").unwrap_or("UNKNOWN")),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "generatedAt": number(status, "generatedAt").unwrap_or(0.0),
        "strategy": text(status, "strategy").unwrap_or(""),
        "planner": text(status, "planner").unwrap_or(""),
        "mode": text(status, "mode").unwrap_or("normal"),
        "providers": providers,
        "ranked": ranked,
    })
}

/// Change detection: everything except `generatedAt`, serialized in key order.
pub fn budget_key(budget: &Value) -> String {
    let mut copy = budget.clone();
    if let Some(map) = copy.as_object_mut() {
        map.insert("generatedAt".into(), json!(0));
    }
    serde_json::to_string(&copy).unwrap_or_default()
}

/// Mode/budget events from a fresh status, ported from pump.ts:286-287.
pub fn mode_events(ctx: &Ctx, budget: &Value, latest: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let previous = latest["mode"]["mode"].as_str().map(str::to_owned);
    let mode = text(budget, "mode").unwrap_or("normal");
    if previous.as_deref() != Some(mode) {
        out.push(json!({
            "type": "mode",
            "data": {
                "mode": mode,
                "previous": optional_string(previous.as_deref()),
                "strategy": text(budget, "strategy").unwrap_or(""),
                "at": ctx.now,
            },
        }));
        if previous.is_some() {
            out.push(json!({
                "type": "alert",
                "data": {
                    "key": "mode",
                    "level": if mode == "emergency" { "warn" } else { "info" },
                    "title": format!("Budget mode changed to {mode}"),
                    "body": format!("{} -> {mode} (strategy {})", previous.unwrap_or_default(), text(budget, "strategy").unwrap_or("")),
                    "at": ctx.now,
                },
            }));
        }
    }
    out
}

/// `status-error` alert, emitted only when its body changes (pump.ts:274-275).
pub fn status_error(ctx: &Ctx, latest: &Value, error: &str) -> Value {
    let body = clip(error, 1000);
    let previous = latest["alerts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["key"] == "status-error")
        .and_then(|a| a["body"].as_str());
    if previous == Some(body.as_str()) {
        return Value::Null;
    }
    json!({
        "type": "alert",
        "data": {
            "key": "status-error",
            "level": "error",
            "title": "Status could not be refreshed",
            "body": body,
            "error": error,
            "at": ctx.now,
        },
    })
}

/// Mode-hold ended activity line and durable marker (pump.ts:279-284).
pub fn mode_hold_ended(ctx: &Ctx, status: &Value) -> io::Result<()> {
    let hold: Value =
        fsutil::read_json(&ctx.pacer_home.join("state/mode-hold.json")).unwrap_or(Value::Null);
    let until = match hold.get("until").and_then(Value::as_f64) {
        Some(until) if until <= ctx.now => until,
        _ => return Ok(()),
    };
    let seen: Option<f64> = fsutil::read_json(&ctx.pacer_home.join("state/mode-hold-ended.json"));
    if seen == Some(until) {
        return Ok(());
    }
    let mode = mode_name(text(status, "mode").unwrap_or("normal"));
    append_activity(
        ctx,
        json!({
            "kind": "mode", "level": "info", "text": format!("Mode hold ended · back to {mode}"),
        }),
    )?;
    fsutil::write_json_atomic(&ctx.pacer_home.join("state/mode-hold-ended.json"), &until)
}

#[derive(Default)]
struct ActivityStatus {
    mode: Option<String>,
    executors: serde_json::Map<String, Value>,
    accounts: serde_json::Map<String, Value>,
    refreshed: serde_json::Map<String, Value>,
}

/// Port of `statusActivity` (`src/link/pump.ts:98-144`). The mirror file's key
/// order is preserved so the JSON bytes match the TypeScript writer.
pub fn status_activity(ctx: &Ctx, status: &Value) -> io::Result<()> {
    let path = ctx.pacer_home.join("state/activity-status.json");
    let prior: Value = fsutil::read_json(&path).unwrap_or_default();
    let mut prev = ActivityStatus {
        mode: prior.get("mode").and_then(Value::as_str).map(str::to_owned),
        executors: prior
            .get("executors")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        accounts: prior
            .get("accounts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        refreshed: prior
            .get("refreshed")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
    };
    let mode = text(status, "mode").unwrap_or("normal").to_owned();
    let mut next = ActivityStatus {
        mode: Some(mode.clone()),
        executors: serde_json::Map::new(),
        accounts: serde_json::Map::new(),
        refreshed: prev.refreshed.clone(),
    };
    if let Some(previous) = &prev.mode
        && previous != &mode
    {
        let reason = match mode.as_str() {
            "relaxed" => "planner behind pace",
            "strict" => "planner ahead of pace",
            "emergency" => "planner out of quota",
            _ => "planner on pace",
        };
        append_activity(
            ctx,
            json!({
                "kind": "mode",
                "level": if mode == "emergency" { "warn" } else { "info" },
                "text": format!("Mode {} → {} · {reason}", mode_name(previous), mode_name(&mode)),
            }),
        )?;
    }
    for provider in status["providers"].as_array().into_iter().flatten() {
        let id = text(provider, "id").unwrap_or("").to_owned();
        let (state, reason): (&str, String) =
            if provider.get("blockedReason").is_some_and(|v| !v.is_null()) {
                (
                    "blocked",
                    text(provider, "blockedReason").unwrap_or("").to_owned(),
                )
            } else if provider.get("brokenReason").is_some_and(|v| !v.is_null()) {
                (
                    "broken",
                    text(provider, "brokenReason").unwrap_or("").to_owned(),
                )
            } else if provider
                .get("unavailableReason")
                .is_some_and(|v| !v.is_null())
                || provider.get("installed") == Some(&Value::Bool(false))
            {
                (
                    "down",
                    text(provider, "unavailableReason")
                        .unwrap_or("not installed")
                        .to_owned(),
                )
            } else {
                let verdict = text(provider, "verdict").unwrap_or("OK");
                ("ok", verdict.to_lowercase().replace('_', " "))
            };
        next.executors.insert(id.clone(), json!(state));
        if prev
            .executors
            .get(&id)
            .is_some_and(|v| v.as_str() != Some(state))
        {
            append_activity(
                ctx,
                json!({
                    "kind": "executor_state",
                    "level": if state == "ok" { "info" } else { "warn" },
                    "executor": id,
                    "text": format!("{} marked {state} · {reason}", executor_name(&id)),
                }),
            )?;
        }
    }
    let mut refreshed = Vec::new();
    for account in status["accounts"].as_array().into_iter().flatten() {
        let name = text(account, "name").unwrap_or("").to_owned();
        let verdict = text(account, "verdict").unwrap_or("UNKNOWN").to_owned();
        next.accounts.insert(name.clone(), json!(verdict));
        let runner = account["runners"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("");
        if prev
            .accounts
            .get(&name)
            .is_some_and(|v| v.as_str() != Some(verdict.as_str()))
        {
            append_activity(
                ctx,
                json!({
                    "kind": "account_state",
                    "level": if verdict == "EXHAUSTED" || verdict == "UNKNOWN" { "warn" } else { "info" },
                    "text": format!("{} marked {} · account budget changed", executor_name(runner), verdict.to_lowercase().replace('_', " ")),
                }),
            )?;
        }
        let captured = account.get("capturedAt").and_then(Value::as_f64);
        if let Some(captured) = captured {
            let last = prev.refreshed.get(&name);
            let fresh = last.is_none()
                || (captured
                    > last
                        .and_then(|v| v.get("capturedAt"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0)
                    && ctx.now
                        - last
                            .and_then(|v| v.get("loggedAt"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                        >= 900.0);
            if fresh {
                refreshed.push(account.clone());
                next.refreshed.insert(
                    name.clone(),
                    json!({"capturedAt": captured, "loggedAt": ctx.now}),
                );
            }
        }
    }
    if !refreshed.is_empty() {
        let mut parts = Vec::new();
        for account in &refreshed {
            let runner = account["runners"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(pct) = account["usedPct"].as_f64() {
                parts.push(format!("{} {}%", executor_name(runner), pct.round() as i64));
            }
        }
        if !parts.is_empty() {
            append_activity(
                ctx,
                json!({
                    "kind": "budget_refreshed", "level": "info",
                    "text": format!("Budgets refreshed · {}", parts.join(" · ")),
                }),
            )?;
        }
    }
    let next_value = json!({
        "mode": mode,
        "executors": next.executors,
        "accounts": next.accounts,
        "refreshed": next.refreshed,
    });
    // Compare as JSON values: key order is preserved by serde_json's
    // `preserve_order` feature, matching the TypeScript object comparison.
    if serde_json::to_string(&prior).unwrap_or_default()
        != serde_json::to_string(&next_value).unwrap_or_default()
    {
        fsutil::write_json_atomic(&path, &next_value)?;
    }
    // Keep the borrow checker honest about the mutable view we just consumed.
    let _ = &mut prev;
    Ok(())
}

fn executor_name(id: &str) -> String {
    id.rsplit_once('#').map_or(id, |(name, _)| name).to_owned()
}

/// `rotateActivity` is a no-op when the log is absent or small enough.
pub fn rotate_activity(ctx: &Ctx) {
    let _ = pacer_store::activity::rotate_activity(ctx);
}

/// Agent-sessions revision change event and its durable "seen" file.
pub fn agent_session_event(ctx: &Ctx, revision: &str) -> io::Result<Option<Value>> {
    let seen = fsutil::read_json::<String>(&ctx.pacer_home.join("link/agent-sessions-seen.json"));
    if seen.as_deref() == Some(revision) {
        return Ok(None);
    }
    let empty = "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";
    if seen.is_none() && revision == empty {
        fsutil::write_json_atomic(
            &ctx.pacer_home.join("link/agent-sessions-seen.json"),
            &revision,
        )?;
        return Ok(None);
    }
    let _ = fs::metadata(&ctx.pacer_home.join("link"));
    Ok(Some(json!({
        "type": "config",
        "data": {"area": "agent-sessions", "at": ctx.now},
    })))
}

/// Record the revision only after a successful outbox publish.
pub fn write_agent_seen(ctx: &Ctx, revision: &str) -> io::Result<()> {
    fsutil::write_json_atomic(
        &ctx.pacer_home.join("link/agent-sessions-seen.json"),
        &revision,
    )
}
