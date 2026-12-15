use super::*;
use serde_json::json;

#[test]
fn shared_accounts_group_rows_without_changing_the_order() {
    let rows = vec![
        json!({"id": "opencode#local", "agent": "opencode", "account": "local", "reason": "ok"}),
        json!({"id": "codex", "agent": "codex", "account": "plan", "reason": "on pace"}),
        json!({"id": "opencode#local@desktop", "agent": "opencode", "account": "local", "reason": "ok"}),
    ];
    assert_eq!(
        render_rows(&rows),
        vec![
            "Account local",
            "1. opencode#local (Local): ok",
            "3. opencode#local@desktop (Local): ok",
            "2. codex (Codex): on pace",
        ]
    );
}

#[test]
fn single_account_rows_stay_flat() {
    let rows = vec![
        json!({"id": "codex", "agent": "codex", "account": "a", "reason": "on pace"}),
        json!({"id": "claude-code", "agent": "claude-code", "account": "b", "reason": "ok"}),
    ];
    assert_eq!(
        render_rows(&rows),
        vec!["1. codex (Codex): on pace", "2. claude-code (Claude): ok"]
    );
}

#[test]
fn the_text_adds_policy_and_exclusions() {
    let result = json!({"policy": {"repoKey": "local:abc", "rev": 3}, "kind": null, "ranked": [],
        "excluded": [{"id": "codex", "reason": "signed out"}, {"id": "cursor", "reason": "paused"}]});
    assert_eq!(
        route_text(&result),
        "Project order · local:abc · revision 3\nno executor available\nexcluded: codex (signed out), cursor (paused)"
    );
}

#[test]
fn an_explanation_reads_like_the_typescript_text() {
    let result = json!({
        "outcome": "chosen", "chosen": {"executor": "codex", "account": "team"},
        "step": {"index": 0, "id": "main"}, "strategy": {"name": "default"},
        "kind": {"value": null, "source": "rules"},
        "reasons": [{"outcome": "pass", "text": "signed in"}, {"outcome": "fail", "text": "over budget"},
                    {"outcome": "warn", "text": "stale"}],
        "fallbacks": [{"executor": "cursor", "state": "excluded", "reason": {"text": "paused"}},
                      {"executor": "claude-code", "state": "ok", "step": 2}],
        "planner": {"state": "known", "tokens": {"median": 1200}},
        "uncertainty": [{"text": "usage is old"}]
    });
    assert_eq!(
        explain_text(&result),
        "Will go to: codex (team) · step 1 main · strategy default\nkind: unknown (rules)\n✓ signed in\n✕ over budget\n! stale\nIf it can't:\n  cursor — paused\n  claude-code (step 2)\nPlanner: about 1200 tokens\nCould differ:\n  usage is old"
    );
    let none = json!({"outcome": "blocked", "kind": {"value": "feature", "source": "brief"},
        "reasons": [], "fallbacks": [], "planner": {"state": "unknown", "reason": "planner_is_executor"},
        "uncertainty": []});
    assert_eq!(
        explain_text(&none),
        "Nothing would run now (blocked).\nkind: feature (brief)\nPlanner: same account as the executor"
    );
}
