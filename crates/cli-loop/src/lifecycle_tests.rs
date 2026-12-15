#![allow(clippy::unwrap_used)]
use super::*;
use crate::rows;
use pacer_cli_kit::args::{Parse, parse};

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn parsed(verb: &pacer_cli_kit::table::Verb, line: &str) -> Parse {
    parse(verb, &words(line))
}

#[test]
fn a_kind_is_taken_as_an_alias_or_refused_with_the_closest() {
    assert_eq!(parse_kind("debug").unwrap(), "debug");
    assert_eq!(parse_kind("fix").unwrap(), "debug");
    assert_eq!(parse_kind("perf").unwrap(), "performance");
    let error = parse_kind("featur").unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert!(
        error
            .message
            .starts_with("unknown kind \"featur\" (allowed: boilerplate, tests,")
    );
    assert!(
        error.message.ends_with("did you mean \"feature\"?"),
        "{}",
        error.message
    );
}

#[test]
fn numbers_keep_integers_and_other_text_is_nan() {
    assert_eq!(number("timeout_min", "5").unwrap(), json!(5));
    assert_eq!(number("timeout_min", " 2.5 ").unwrap(), json!(2.5));
    assert_eq!(number("timeout_min", "").unwrap(), json!(0));
    let error = number("acceptance_timeout_min", "soon").unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert_eq!(
        error.message,
        "acceptance_timeout_min: Invalid input: expected number, received NaN"
    );
    assert!(number("timeout_min", "inf").is_err());
}

#[test]
fn a_repo_flag_resolves_dots_against_the_current_directory() {
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(resolve("."), cwd);
    assert_eq!(resolve("/a/b/../c/./d"), PathBuf::from("/a/c/d"));
}

#[test]
fn only_settled_states_end_a_wait() {
    for state in [
        "done",
        "partial",
        "failed",
        "limit",
        "stopped",
        "needs_input",
    ] {
        assert!(terminal(&json!({"state": state})), "{state}");
    }
    for state in ["queued", "running", "waiting_retry"] {
        assert!(!terminal(&json!({"state": state})), "{state}");
    }
}

#[test]
fn the_placement_note_appears_only_when_current_became_new() {
    let note = placement_note(
        &json!({"placement": {"requested": "current", "mode": "new", "why": "busy"}}),
    );
    assert_eq!(
        note.as_deref(),
        Some("placement: current overridden to new (busy)")
    );
    assert!(
        placement_note(&json!({"placement": {"requested": "new", "mode": "new", "why": "x"}}))
            .is_none()
    );
    assert!(placement_note(&json!({"placement": null})).is_none());
}

#[test]
fn delegate_takes_every_flag_the_usage_lists() {
    let line = "--title t --brief-file - --goal g --repo . --kind fix --scope s --acceptance true --acceptance-timeout-min 3 --acceptance-pipefail --constraints c --context x --executor codex --difficulty simple --model m --timeout-min 5 --wait --json --force --worktree new --worktree-base head --worktree-reason r --interactive --group g1 --no-grant";
    let Parse::Ok(args) = parsed(&rows::DELEGATE, line) else {
        panic!("not parsed");
    };
    assert_eq!(args.flag("kind"), Some("fix"));
    assert_eq!(args.flag("brief-file"), Some("-"));
    for boolean in [
        "wait",
        "json",
        "force",
        "interactive",
        "no-grant",
        "acceptance-pipefail",
    ] {
        assert!(args.has(boolean), "{boolean}");
    }
    assert!(matches!(
        parsed(&rows::DELEGATE, "--bogus"),
        Parse::Usage(_)
    ));
    // A flag that takes a value never swallows the next flag as a boolean.
    assert!(matches!(parsed(&rows::DELEGATE, "--goal"), Parse::Usage(_)));
}

#[test]
fn wait_needs_an_id_and_a_timeout_from_one_to_three_thousand() {
    assert!(matches!(parsed(&rows::WAIT, ""), Parse::Usage(_)));
    for bad in [
        "t-1 --timeout 0",
        "t-1 --timeout 3001",
        "t-1 --timeout soon",
    ] {
        assert!(matches!(parsed(&rows::WAIT, bad), Parse::Usage(_)), "{bad}");
    }
    let Parse::Ok(args) = parsed(&rows::WAIT, "t-1 --timeout 3000 --json") else {
        panic!("not parsed");
    };
    assert_eq!(
        (args.pos(0), args.flag("timeout")),
        (Some("t-1"), Some("3000"))
    );
}

#[test]
fn stop_and_retry_need_an_id() {
    assert!(matches!(parsed(&rows::STOP, ""), Parse::Usage(_)));
    assert!(matches!(parsed(&rows::RETRY, "--json"), Parse::Usage(_)));
    assert!(matches!(
        parsed(&rows::RETRY, "t-1 --executor codex"),
        Parse::Ok(_)
    ));
}

#[test]
fn the_rows_keep_the_exit_codes_the_typescript_cli_gave() {
    // A refused or failed command exits 2; a wait that ran out of time exits 2; a task that did
    // not finish `done`, and a service that is not running, exit 1 for `delegate --wait`.
    assert_eq!(rows::DELEGATE.exit_code("failed"), 1);
    assert_eq!(rows::DELEGATE.exit_code("service_not_running"), 1);
    assert_eq!(rows::DELEGATE.exit_code("invalid input"), 2);
    assert_eq!(rows::WAIT.exit_code("timeout"), 2);
    assert_eq!(rows::STOP.exit_code("conflict"), 2);
    assert_eq!(rows::RETRY.exit_code("not_found"), 2);
}

#[test]
fn a_missing_service_is_a_fast_exit_one() {
    let error = not_running("--wait");
    assert_eq!(error.exit, Some(1));
    assert!(
        error
            .message
            .starts_with("service_not_running: --wait needs"),
        "{}",
        error.message
    );
}

#[test]
fn json_output_leaves_out_what_the_typescript_cli_left_out() {
    let summary = ts_summary(
        json!({"task_id": "t-1", "kind": null, "requested_executor": null, "placement": null}),
    );
    assert_eq!(summary, json!({"task_id": "t-1", "placement": null}));
    let kept = ts_summary(json!({"kind": "debug", "requested_executor": "codex"}));
    assert_eq!(
        kept,
        json!({"kind": "debug", "requested_executor": "codex"})
    );
    let mut record =
        json!({"timeoutS": 1800.0, "brief": {"timeout_min": 30.0, "ratio": 0.5}, "rows": [2.0]});
    whole_numbers(&mut record);
    assert_eq!(
        record,
        json!({"timeoutS": 1800, "brief": {"timeout_min": 30, "ratio": 0.5}, "rows": [2]})
    );
    assert_eq!(record["timeoutS"].to_string(), "1800");
}

#[test]
fn a_record_is_read_without_creating_the_store() {
    let home = std::env::temp_dir().join(format!("pacer-lifecycle-ro-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    assert!(stored(&home, "t-20261214-000000-aaaa").is_none());
    assert!(!home.join("state").exists(), "the read created the store");
    std::fs::remove_dir_all(&home).unwrap();
}
