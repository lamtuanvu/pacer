use super::*;
use serde_json::json;

#[test]
fn ages_round_like_javascript() {
    assert_eq!(age(&json!(null)), "never");
    assert_eq!(age(&json!(90)), "2m ago");
    assert_eq!(age(&json!(5400)), "2h ago");
    assert_eq!(age(&json!(86400 * 3)), "3d ago");
}

#[test]
fn an_account_row_carries_its_verdict_window_and_hint() {
    let row = json!({"account": "claude", "kind": "claude", "source": null, "ageS": null,
        "stale": true, "verdict": "UNKNOWN", "usedPct": null, "window": null,
        "error": "no data", "hint": "start a session"});
    assert_eq!(
        account_lines(&row),
        vec![
            "claude (claude) · no data · never · stale · UNKNOWN",
            "  no data"
        ]
    );
    let live = json!({"account": "codex", "kind": "codex", "source": "rollout", "ageS": 120,
        "stale": false, "verdict": "ON_PACE", "usedPct": 49.5, "window": "weekly",
        "error": null, "hint": "rely on limit errors"});
    assert_eq!(
        account_lines(&live),
        vec![
            "codex (codex) · rollout · 2m ago · ON_PACE 50% weekly",
            "  rely on limit errors"
        ]
    );
}
