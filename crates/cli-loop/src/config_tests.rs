use super::{entry_line, set_lines};
use serde_json::json;

#[test]
fn a_setting_prints_its_value_and_source() {
    assert_eq!(
        entry_line("update_check", &json!({"value": true, "source": "default"})),
        "update_check: true (default)"
    );
    assert_eq!(
        entry_line(
            "planner",
            &json!({"value": "codex", "source": "/h/strategy.yaml"})
        ),
        "planner: \"codex\" (/h/strategy.yaml)"
    );
}

#[test]
fn a_change_prints_the_diff_the_notes_and_the_undo() {
    let result = json!({"key": "update_check", "value": false, "previous": true,
        "diff": "--- a\n+++ a", "undo": "pacer config set update_check true",
        "hint": "PACER_BACKEND overrides it", "warning": ""});
    assert_eq!(
        set_lines(&result),
        "update_check: true → false\n--- a\n+++ a\nPACER_BACKEND overrides it\nUndo: pacer config set update_check true"
    );
    let bare = json!({"key": "k", "value": 1, "previous": 2, "diff": "", "undo": "u"});
    assert_eq!(set_lines(&bare), "k: 2 → 1\nUndo: u");
}
