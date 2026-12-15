#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::support::LocalHost;

fn strategy() -> Value {
    json!({
        "name": "default",
        "planner": {"agent": "claude-code", "account": "claude"},
        "accounts": {"claude": {"name": "claude", "kind": "claude"},
            "codex": {"name": "codex", "kind": "codex"},
            "cur": {"name": "cur", "kind": "cursor"}},
        "runners": {
            "claude-code": {"id": "claude-code", "agent": "claude-code", "account": "claude", "enabled": true},
            "codex": {"id": "codex", "agent": "codex", "account": "codex", "enabled": true},
            "codex@box": {"id": "codex@box", "agent": "codex", "account": "codex", "host": "box", "enabled": true},
            "cursor": {"id": "cursor", "agent": "cursor", "account": "cur", "enabled": true}},
        "runnerAliases": {},
        "routing": [{"kinds": null, "executors": ["codex", "cursor", "codex@box", "claude-code"]}],
        "pacing": {"policy": "priority", "order": ["codex", "cursor", "codex@box", "claude-code"],
            "accounts": "spread", "fillThreshold": 80},
        "dispatch": {"tierTargets": {"simple": "small", "standard": "medium", "complex": "frontier"}},
    })
}

fn provider(id: &str, account: &str) -> Value {
    json!({"id": id, "account": account, "usage": "quota", "windows": [], "binding": null,
        "verdict": "AHEAD", "installed": true, "stale": false,
        "eligibility": {"state": "eligible", "reasons": [], "evaluatedAt": 1, "validUntil": null,
            "evidenceAgeS": null, "availability": "ready", "budget": "permitted", "spendingRisk": "unknown"}})
}

fn providers() -> Vec<Value> {
    vec![
        provider("claude-code", "claude"),
        provider("codex", "codex"),
        provider("codex@box", "codex"),
        provider("cursor", "cur"),
    ]
}

fn run(selection: Option<&Selection>, difficulty: Option<&str>) -> Value {
    let s = strategy();
    route(&RouteRequest {
        strategy: &s,
        providers: &providers(),
        kind: None,
        selection,
        difficulty,
        slots: &SlotUse::default(),
        hosts: &LocalHost,
    })
}

fn excluded(out: &Value) -> Vec<(String, String)> {
    out["excluded"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            (
                e["id"].as_str().unwrap_or("").to_owned(),
                e["reason"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

#[test]
fn host_and_unverified_cursor_runners_are_excluded_in_the_ranking() {
    let out = run(None, None);
    let why = excluded(&out);
    assert!(
        why.contains(&("codex@box".into(), "remote hosts not available".into())),
        "{why:?}"
    );
    assert!(
        why.contains(&(
            "cursor".into(),
            "cursor ACP not verified in this build".into()
        )),
        "{why:?}"
    );
    let ids: Vec<&str> = out["ranked"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["codex"]);
    assert_eq!(out["kind"], Value::Null);
    assert!(out["uncertain"].is_array());
}

#[test]
fn a_project_selection_fixes_the_order_and_lists_the_rest_as_policy_exclusions() {
    let s = strategy();
    let projects = json!({"projects": {"k": {"rev": 2, "executors": ["codex#codex@local"]}}});
    let selection = crate::project::project_selection(&s, "k", &projects).expect("strict");
    let out = run(Some(&selection), None);
    assert_eq!(out["policy"]["repoKey"], "k");
    assert_eq!(out["ranked"][0]["id"], "codex");
    let why = excluded(&out);
    assert!(
        why.contains(&("claude-code".into(), "project policy (k)".into())),
        "{why:?}"
    );
    assert!(
        why.contains(&("cursor".into(), "project policy (k)".into())),
        "{why:?}"
    );
    let keys: Vec<&str> = out
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec!["policy", "kind", "ranked", "uncertain", "excluded"]
    );
}

#[test]
fn complex_work_with_only_the_planner_reaching_the_tier_falls_back_to_the_planner() {
    let mut s = strategy();
    s["runners"]["codex"]["models"] = json!([{"id": "m", "tier": "small"}]);
    s["runners"]["claude-code"]["models"] = json!([{"id": "o", "tier": "frontier"}]);
    let out = route(&RouteRequest {
        strategy: &s,
        providers: &providers(),
        kind: None,
        selection: None,
        difficulty: Some("complex"),
        slots: &SlotUse::default(),
        hosts: &LocalHost,
    });
    assert_eq!(out["ranked"][0]["id"], "claude-code", "{out}");
    assert_eq!(out["ranked"][0]["tierFallback"]["targetTier"], "frontier");
    let simple = run(None, Some("simple"));
    assert!(simple["ranked"][0].get("tierFallback").is_none());
}

#[test]
fn the_fallback_tier_guards_only_complex_work_or_a_minimum() {
    let targets = json!({"simple": "small", "standard": "medium", "complex": "frontier"});
    assert_eq!(
        fallback_tier(Some("complex"), &targets, None),
        Some("frontier")
    );
    assert_eq!(fallback_tier(Some("simple"), &targets, None), None);
    assert_eq!(
        fallback_tier(None, &targets, Some("frontier")),
        Some("frontier")
    );
    assert_eq!(fallback_tier(None, &targets, None), None);
}

#[test]
fn a_scoped_status_moves_the_runners_a_project_policy_leaves_out_to_excluded() {
    let strategy = strategy();
    let row = |id: &str| json!({"id": id});
    let mut status = json!({
        "providers": providers(),
        "executors": {"ranked": [row("codex"), row("cursor")], "uncertain": [row("claude-code")],
            "excluded": [json!({"id": "codex@box", "reason": "Host offline"})]},
    });
    let selection = Selection {
        repo_key: "r".into(),
        rev: json!(1),
        references: json!(["codex"]),
        executors: vec!["codex".into()],
    };
    scope_status(&strategy, &mut status, &selection);
    assert_eq!(status["executors"]["ranked"], json!([row("codex")]));
    assert_eq!(status["executors"]["uncertain"], json!([]));
    let excluded = status["executors"]["excluded"].as_array().unwrap();
    let reason = |id: &str| {
        excluded
            .iter()
            .find(|e| e["id"] == id)
            .map(|e| e["reason"].clone())
    };
    // A runner the status already excluded keeps its own reason.
    assert_eq!(reason("codex@box"), Some(json!("Host offline")));
    assert_eq!(reason("cursor"), Some(json!("project policy (r)")));
    assert_eq!(reason("claude-code"), Some(json!("project policy (r)")));
    assert_eq!(reason("codex"), None);
}
