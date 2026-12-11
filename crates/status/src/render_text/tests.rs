#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;

fn status() -> Value {
    json!({
        "generatedAt": 1000,
        "planner": "claude-code",
        "mode": "normal",
        "policy": {"mode": "closed", "plugins": 1},
        "calendarPace": true,
        "providers": [
            {"id": "claude-code", "agent": "claude-code", "verdict": "ON_PACE",
             "usageState": {"freshness": "fresh", "windows": [
                {"name": "weekly", "usedPct": 41.5, "pace": 30.4, "activeHoursLeft": 12.5, "verdict": "AHEAD"},
                {"name": "5h", "usedPct": null, "verdict": "UNKNOWN"}]},
             "windows": []},
            {"id": "codex#work", "agent": "codex", "account": "work", "windows": [],
             "eligibility": {"state": "ineligible", "reasons": [{"code": "signed_out"}, {"code": "odd"}],
                             "evidenceAgeS": 100, "evaluatedAt": 990, "budget": "ok"}},
            {"id": "grok", "agent": "grok", "account": "work", "windows": [], "brokenReason": "bad login"},
            {"id": "local", "windows": [], "usage": "unmetered"},
            {"id": "cursor", "agent": "cursor", "windows": []},
        ],
        "executors": {
            "ranked": [{"id": "codex", "fallback": "uncertain"}, {"id": "cursor"}],
            "excluded": [{"id": "grok", "reason": "broken"}, {"id": "claude-code", "reason": "planner"}],
            "tierFallback": {"runner": "codex", "targetTier": "complex"},
        },
        "paused": {"until": 3600, "reason": null, "by": null},
    })
}

#[test]
fn renders_every_row_kind_and_the_summary_lines() {
    let text = render_text(&status(), None);
    assert_eq!(
        text,
        "- Claude: weekly 42% (pace 30%, 13 active-h left) AHEAD; 5h ?\n\
         - Local: local, unmetered OK\n\
         - Cursor: unavailable (no data)\n\
         Account work\n\
         - Codex (work): Unavailable · Sign-in is required; Execution evidence needs attention · observed 1m ago\n\
         - Grok Build: Not working · bad login\n\
         Delegation paused until 01:00 — do the work yourself or wait.\n\
         policy: closed (1 plugin)\n\
         Mode: NORMAL - Claude is on pace. Delegate execution (multi-file edits, test/fix loops, boilerplate, migrations). Claude may do tiny edits (about 20 lines, one file) itself.\n\
         Executor preference: codex (uncertain fallback) > cursor (excluded: grok: broken)\n\
         Tier fallback: complex tasks route to codex (no other complex executor available).\n\
         Pace clock: calendar (not enough activity history yet)"
    );
}

#[test]
fn an_unmeasured_planner_and_no_executors() {
    let status = json!({"planner": "claude-code", "mode": "emergency", "providers": [],
        "executors": {"ranked": [], "excluded": [{"id": "codex", "reason": "disabled"}]},
        "calendarPace": false});
    assert_eq!(
        render_text(&status, None),
        "policy: unknown\n\
         Mode: EMERGENCY - Claude usage not measured yet (waiting for the first status-line update).\n\
         No executor available (codex: disabled). Claude does the work; keep it lean.\n\
         Pace clock: learned activity"
    );
}

#[test]
fn rounding_follows_to_fixed() {
    assert_eq!(fixed0(0.5), "1");
    assert_eq!(fixed0(2.5), "3");
    assert_eq!(fixed0(-2.5), "-3");
    assert_eq!(fixed0(-0.2), "-0");
    assert_eq!(fixed0(99.4), "99");
}

#[test]
fn runner_names_follow_the_view_model() {
    assert_eq!(display_name("claude-code#a@h"), "Claude Code (a)");
    assert_eq!(display_name("opencode#byteplus"), "BytePlus");
    assert_eq!(display_name("weird id"), "Weird id");
    assert_eq!(display_name("opencode"), "OpenCode");
}
