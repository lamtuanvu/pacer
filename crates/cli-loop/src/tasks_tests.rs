use super::*;
use serde_json::json;

#[test]
fn a_list_row_pads_state_and_executor_and_clips_the_goal() {
    let task = json!({"id": "t-1", "state": "queued", "goal": "g".repeat(80),
        "executor": null, "account": null, "model": null});
    assert_eq!(
        list_line(&task),
        format!("t-1  queued    -             {}", "g".repeat(60))
    );
    let running = json!({"id": "t-2", "state": "running", "goal": "fix", "executor": "codex",
        "account": "team", "model": "m1", "placement": {"mode": "new", "why": "isolated"}});
    assert_eq!(
        list_line(&running),
        "t-2  running   codex         team · m1  fix  new (isolated)"
    );
}

#[test]
fn a_task_shows_its_attempts_and_result() {
    let task = json!({"id": "t-3", "state": "done", "executor": "codex", "account": null, "model": null,
        "brief": {"goal": "add x"}, "repo": {"path": "/r"},
        "attempts": [{"executor": "cursor", "exitCode": 1, "limitHit": true, "timedOut": false},
                     {"executor": "codex", "exitCode": 0}],
        "files": ["M a.rs"], "summary": "did it",
        "acceptance": {"cmd": "make test", "state": "failed"}});
    assert_eq!(
        render_task(&task),
        "t-3  done  executor: codex\ngoal: add x\nrepo: /r\nattempts: cursor (exit 1, limit) > codex (exit 0)\nfiles:\nM a.rs\nacceptance: make test -> FAIL\nreport:\ndid it"
    );
}

#[test]
fn a_queued_task_has_no_result_section() {
    let task = json!({"id": "t-4", "state": "queued", "brief": {"goal": "g"}, "repo": {"path": "/r"},
        "attempts": [], "files": [], "summary": null, "acceptance": {"state": "none", "cmd": null}});
    assert_eq!(
        render_task(&task),
        "t-4  queued  executor: -\ngoal: g\nrepo: /r"
    );
}

#[test]
fn the_report_keeps_its_last_1500_characters() {
    let report = format!("{}{}", "a".repeat(10), "b".repeat(1500));
    assert_eq!(tail(&report), "b".repeat(1500));
    assert_eq!(tail("short"), "short");
}
