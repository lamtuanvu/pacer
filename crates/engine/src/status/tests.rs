#![allow(clippy::unwrap_used)]
use super::*;

pub(crate) fn strategy() -> Value {
    json!({
        "name": "default",
        "planner": {"agent": "claude-code", "account": "claude"},
        "accounts": {
            "claude": {"name": "claude", "kind": "claude"},
            "codex": {"name": "codex", "kind": "codex"},
        },
        "runners": {
            "claude-code": {"agent": "claude-code", "account": "claude", "enabled": true},
            "codex": {"agent": "codex", "account": "codex", "enabled": true},
        },
        "runnerAliases": {},
        "routing": [{"kinds": null, "executors": ["codex", "claude-code"]}],
        "pacing": {"policy": "priority", "order": ["codex", "claude-code"], "accounts": "spread", "fillThreshold": 80},
    })
}

pub(crate) fn provider(id: &str, account: &str, verdict: &str) -> Value {
    json!({
        "id": id,
        "account": account,
        "usage": "quota",
        "windows": [],
        "binding": null,
        "verdict": verdict,
        "usageState": {"verdict": verdict},
        "installed": true,
        "stale": false,
        "eligibility": {
            "state": "eligible",
            "reasons": [],
            "evaluatedAt": 100,
            "validUntil": null,
            "evidenceAgeS": null,
            "availability": "ready",
            "budget": "permitted",
            "spendingRisk": "unknown",
        },
    })
}

#[test]
fn compose_ranks_and_derives_mode_from_planner_verdict() {
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "providers": [
            provider("codex", "codex", "ON_PACE"),
            provider("claude-code", "claude", "AHEAD"),
        ],
        "accounts": [{"name": "claude", "kind": "claude", "verdict": "AHEAD", "resetsAt": 200.0, "runners": ["claude-code"], "stale": false, "capturedAt": 90.0, "usedPct": 50.0, "window": "5h", "source": "native"}],
    }));
    assert_eq!(status["mode"], "strict");
    assert_eq!(status["generatedAt"], 100.0);
    assert!(!status["executors"]["ranked"].as_array().unwrap().is_empty());
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[test]
fn compose_keeps_typescript_status_key_order() {
    let mut down = provider("codex", "codex", "ON_PACE");
    down["installed"] = json!(false);
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "policy": {"mode": "open", "plugins": 0},
        "warnings": ["w"],
        "providers": [down, provider("claude-code", "claude", "ON_PACE")],
    }));
    assert_eq!(
        keys(&status),
        [
            "policy",
            "paused",
            "modeHold",
            "generatedAt",
            "strategy",
            "planner",
            "mode",
            "disabled",
            "calendarPace",
            "warnings",
            "accounts",
            "providers",
            "executors"
        ]
    );
    assert_eq!(
        keys(&status["executors"]),
        ["ranked", "excluded", "uncertain"]
    );
    assert_eq!(
        keys(&status["executors"]["excluded"][0]),
        ["id", "account", "reason", "eligibility"]
    );
}

#[test]
fn compose_spells_the_planner_account_as_compute_status_does() {
    let mut strategy = strategy();
    strategy["accounts"] = json!({
        "claude": {"name": "claude", "kind": "claude"},
        "work": {"name": "work", "kind": "claude"},
    });
    let status = compose_status(&json!({"now": 100.0, "strategy": strategy, "providers": []}));
    assert_eq!(status["planner"], "claude-code#claude");
}

#[test]
fn mode_hold_overrides_planner_verdict() {
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "modeHold": {"mode": "emergency", "until": 160.0},
        "providers": [provider("claude-code", "claude", "ON_PACE")],
    }));
    assert_eq!(status["mode"], "emergency");
}

/// The mode rule: the planner runner's record verdict decides (its provider row's
/// verdict never overrides the record), a planner without a record stays normal,
/// and an active hold wins over both.
#[test]
fn mode_rule_matches_typescript_planner_mode_and_hold() {
    // The account's own ON_PACE never softens an exhausted planner runner.
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "providers": [
            provider("codex", "codex", "ON_PACE"),
            provider("claude-code", "claude", "EXHAUSTED"),
        ],
    }));
    assert_eq!(status["mode"], "emergency");
    // The record's verdict wins over the row's provider verdict.
    let mut on_pace = provider("claude-code", "claude", "ON_PACE");
    on_pace["usageState"] = json!({"verdict": "EXHAUSTED"});
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "providers": [on_pace],
    }));
    assert_eq!(status["mode"], "emergency");
    // A planner row without a record stays normal, like TypeScript's missing record.
    let mut no_record = provider("claude-code", "claude", "EXHAUSTED");
    no_record.as_object_mut().unwrap().remove("usageState");
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "providers": [no_record],
    }));
    assert_eq!(status["mode"], "normal");
    // No provider whose id is the planner runner: normal.
    let status = compose_status(&json!({
        "now": 100.0,
        "strategy": strategy(),
        "providers": [provider("codex", "codex", "EXHAUSTED")],
    }));
    assert_eq!(status["mode"], "normal");
    assert_eq!(status_mode(&Value::Null, None), "normal");
    // An active hold wins over the planner's verdict.
    assert_eq!(
        status_mode(
            &json!({"mode": "relaxed", "until": 160.0}),
            Some("EXHAUSTED")
        ),
        "relaxed"
    );
}

#[test]
fn limits_rows_match_typescript_hints() {
    let status = json!({
        "accounts": [
            {"name": "claude", "kind": "claude", "verdict": "UNKNOWN", "capturedAt": null, "stale": false, "usedPct": null, "window": null, "resetsAt": null, "runners": ["claude-code"], "source": "native"},
            {"name": "codex", "kind": "codex", "verdict": "ON_PACE", "capturedAt": 50.0, "stale": true, "usedPct": 10.0, "window": "5h", "resetsAt": 200.0, "runners": ["codex"], "source": "native", "remoteHost": "box"},
        ],
        "providers": [
            {"account": "claude", "error": "boom"},
            {"account": "codex"},
        ],
    });
    let rows = limits_rows_from_status(&status, 100.0);
    assert_eq!(
        rows[0]["hint"],
        "start a Claude Code session with pacer's status line, or rely on limit errors"
    );
    assert_eq!(rows[0]["error"], "boom");
    assert_eq!(rows[0]["source"], Value::Null);
    assert_eq!(rows[1]["source"], "native (via box)");
    assert_eq!(rows[1]["ageS"], 50.0);
    assert_eq!(
        rows[1]["hint"],
        "numbers are older than the freshness limit; they no longer decide routing"
    );
}

#[test]
fn default_hold_until_uses_planner_reset_or_week() {
    let with_reset = json!({"accounts": [{"name": "claude", "resetsAt": 250.0}]});
    assert_eq!(default_mode_hold_until(&with_reset, "claude", 100.0), 250.0);
    assert_eq!(
        default_mode_hold_until(&json!({"accounts": []}), "claude", 100.0),
        100.0 + 7.0 * 86400.0
    );
}

#[test]
fn rank_route_returns_kind_and_lists() {
    let result = rank_route(&json!({
        "strategy": strategy(),
        "kind": "docs",
        "providers": [provider("codex", "codex", "ON_PACE")],
    }));
    assert_eq!(result["kind"], "docs");
    assert!(result.get("ranked").is_some());
    assert!(result.get("excluded").is_some());
}
