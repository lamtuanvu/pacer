use super::*;
use serde_json::json;

#[test]
fn no_running_work_prints_nothing() {
    assert!(running_work_lines(&json!({"tasks": [], "sessions": []})).is_empty());
}

#[test]
fn running_work_counts_then_names_older_runners_and_hosts() {
    let work = json!({
        "tasks": [
            {"task_id": "t-1", "runner_pacer": "0.1.0", "older": true},
            {"task_id": "t-2", "runner_pacer": "9.9.9", "older": false}
        ],
        "sessions": [
            {"kind": "terminal", "id": "s-1", "pacer": null, "older": true, "reopen_to_update": true},
            {"kind": "agent", "id": "s\u{1b}2", "pacer": "0.1.0", "older": true, "reopen_to_update": false}
        ]
    });
    assert_eq!(
        running_work_lines(&work),
        vec![
            "running work: 2 tasks, 2 sessions",
            "  task t-1 on runner 0.1.0 (older)",
            "  terminal s-1 on host from an older release (older; Reopen to update)",
            "  session s?2 on host 0.1.0 (older)",
        ]
    );
    let one = json!({"tasks": [{"task_id": "t", "older": false}], "sessions": []});
    assert_eq!(
        running_work_lines(&one),
        vec!["running work: 1 task, 0 sessions"]
    );
}
