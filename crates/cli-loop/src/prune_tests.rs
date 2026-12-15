#![allow(clippy::unwrap_used)]
use super::*;
use crate::rows;
use pacer_cli_kit::args::{Parse, parse};

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn prune_takes_dry_run_and_json_but_no_argument() {
    let Parse::Ok(args) = parse(&rows::PRUNE, &words("--dry-run --json")) else {
        panic!("not parsed");
    };
    assert!(args.has("dry-run") && args.has("json"));
    assert!(matches!(
        parse(&rows::PRUNE, &words("extra")),
        Parse::Usage(_)
    ));
    assert!(matches!(
        parse(&rows::PRUNE, &words("--force")),
        Parse::Usage(_)
    ));
}

#[test]
fn restore_needs_one_id() {
    assert!(matches!(parse(&rows::RESTORE, &words("")), Parse::Usage(_)));
    assert!(matches!(
        parse(&rows::RESTORE, &words("t-1 t-2")),
        Parse::Usage(_)
    ));
    assert!(matches!(
        parse(&rows::RESTORE, &words("t-1 --json")),
        Parse::Ok(_)
    ));
}

#[test]
fn the_prune_text_lists_each_task_with_its_files_and_the_totals() {
    let result = json!({
        "dryRun": false, "bytesSaved": 120, "workingSetBytes": 4096.0,
        "tasks": [
            {"id": "t-1", "archivePath": "/a/2026-11/t-1", "files": ["/h/tasks/t-1.log", "/h/tasks/t-1.md"], "bytes": 4096, "bytesSaved": 120},
            {"id": "t-2", "archivePath": "/a/2026-11/t-2", "files": [], "bytes": 0, "bytesSaved": 0}
        ]
    });
    assert_eq!(
        render_prune(&result),
        "t-1 -> /a/2026-11/t-1\n  /h/tasks/t-1.log\n  /h/tasks/t-1.md\nt-2 -> /a/2026-11/t-2\narchived 2 tasks; 120 bytes saved; 4096 bytes removed from working set"
    );
}

#[test]
fn a_dry_run_says_would_archive_and_an_empty_run_still_prints_the_totals() {
    let result = json!({"dryRun": true, "bytesSaved": 0, "workingSetBytes": 0, "tasks": []});
    assert_eq!(
        render_prune(&result),
        "would archive 0 tasks; 0 bytes saved; 0 bytes removed from working set"
    );
}

#[test]
fn the_json_keeps_the_key_order_of_the_typescript_result() {
    let result =
        json!({"dryRun": true, "bytesSaved": 5, "workingSetBytes": 6, "tasks": [], "extra": 1});
    let ordered = ts_order(&result);
    let keys: Vec<&String> = ordered.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["dryRun", "tasks", "bytesSaved", "workingSetBytes", "extra"]
    );
}
