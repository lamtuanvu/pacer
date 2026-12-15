use super::render;
use serde_json::json;

#[test]
fn nothing_to_clean_when_the_lists_are_empty() {
    let empty = json!({"removed": [], "kept": [], "worktree_bytes": []});
    assert_eq!(render(&empty, false), "nothing to clean");
    assert_eq!(render(&empty, true), "nothing to clean");
}

#[test]
fn removed_then_kept_lines_as_typescript_printed_them() {
    let result = json!({"removed": ["t-1", "t-2"], "kept": [{"id": "t-3", "reason": "worktree has uncommitted changes"}],
        "worktree_bytes": [{"id": "t-1", "bytes": 10}, {"id": "t-2", "bytes": 32}]});
    assert_eq!(
        render(&result, false),
        "t-1 removed\nt-2 removed\nt-3 kept: worktree has uncommitted changes"
    );
}

#[test]
fn a_dry_run_adds_the_size_it_would_free() {
    let result = json!({"removed": ["t-1", "t-2"], "kept": [],
        "worktree_bytes": [{"id": "t-1", "bytes": 10}, {"id": "t-2", "bytes": 32}]});
    assert_eq!(
        render(&result, true),
        "t-1 would be removed\nt-2 would be removed\nwould free 42 bytes in 2 worktrees"
    );
    let one =
        json!({"removed": ["t-1"], "kept": [], "worktree_bytes": [{"id": "t-1", "bytes": 1}]});
    assert!(render(&one, true).ends_with("would free 1 bytes in 1 worktree"));
}
