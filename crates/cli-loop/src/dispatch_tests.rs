#![allow(clippy::unwrap_used)]
use super::*;
use crate::dispatch_text::{preview_text, tree_text};
use pacer_cli_kit::client::timeout_for;
use std::time::Duration;

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn planned(line: &str) -> Result<Plan, CliError> {
    let words = words(line);
    let flags = command_args(words.get(1..).unwrap_or(&[]), &VALUES, &BOOLEANS)?;
    plan(words.first().map_or("", String::as_str), &flags)
}

fn message(line: &str) -> String {
    planned(line).err().unwrap().message
}

#[test]
fn options_are_the_ones_commandargs_took() {
    assert_eq!(
        message("list --bogus"),
        "unknown option or missing value: --bogus"
    );
    // A value never starts with `--`, and `--name=value` is not a spelling.
    assert_eq!(
        message("list --state --json"),
        "unknown option or missing value: --state"
    );
    assert_eq!(
        message("list --state=queued"),
        "unknown option or missing value: --state=queued"
    );
    assert_eq!(message("list --json --json"), "duplicate option: --json");
    // A flag of another subcommand is accepted and ignored, and a value may be `-x`.
    assert!(planned("tree --id -x --goal g").is_ok());
}

#[test]
fn a_missing_requirement_is_the_usage_line() {
    for line in [
        "submit --goal g",
        "submit --repo r",
        "child --goal g",
        "tree",
        "wait",
        "retry --id x",
        "answer --id x --request-id r",
        "dependencies --id x",
        "waive --id x --dependency d --expect-rev 1",
        "enforcement",
        "probe --repo r",
        "learning-reset",
        "bogus",
        "",
    ] {
        assert_eq!(message(line), USAGE, "{line}");
    }
    assert_eq!(message("review --id x"), "Choose --accept or --reject");
    assert_eq!(
        message("review --id x --accept --reject"),
        "Choose --accept or --reject"
    );
}

#[test]
fn parameters_follow_the_typescript_command() {
    let plan = planned("events --id t-1").unwrap();
    assert_eq!(plan.op, "dispatch.events");
    assert_eq!(Value::Object(plan.params), json!({"id": "t-1", "after": 0}));
    let plan = planned("wait --id t-1").unwrap();
    assert_eq!(plan.params["timeout_s"], 600);
    let plan = planned("stop --id t-1 --expect-rev 7").unwrap();
    assert_eq!(plan.params["expect_rev"], 7);
    assert!(
        planned("stop --id t-1")
            .unwrap()
            .params
            .get("expect_rev")
            .is_none()
    );
    let plan = planned("review --id t-1 --reject --note n").unwrap();
    assert_eq!(
        Value::Object(plan.params),
        json!({"id": "t-1", "accepted": false, "note": "n"})
    );
    let plan = planned("dependencies --id t-1 --expect-rev 3 --depends-on a,,b").unwrap();
    assert_eq!(plan.params["dependencies"], json!(["a", "b"]));
    let plan = planned("refresh --force --executor codex").unwrap();
    assert_eq!(plan.params["runner"], "codex");
    assert_eq!(plan.params["force"], true);
    let plan = planned("learning-reset --repo /r --exclude").unwrap();
    assert_eq!(plan.op, "dispatch.learning.reset");
    assert_eq!(plan.params["excluded"], true);
    let plan = planned("probe --repo /r --executor codex").unwrap();
    assert_eq!(plan.op, "dispatch.enforcement.probe");
    assert_eq!(plan.params["runner"], "codex");
}

#[test]
fn submit_options_keep_their_key_order_and_refuse_nan() {
    let plan = planned(
        "submit --repo /r --goal g --priority 3 --tools --min-tier medium --model m --allow-delegation --acceptance-timeout-min 5",
    )
    .unwrap();
    let keys: Vec<&str> = plan.params.keys().map(String::as_str).collect();
    assert_eq!(keys, ["goal", "acceptance_timeout_min", "repo", "options"]);
    assert_eq!(
        plan.params["options"],
        json!({"requirements": {"minTier": "medium", "tools": true}, "model": "m", "priority": 3, "allowDelegation": true})
    );
    assert_eq!(
        message("submit --repo /r --goal g --priority abc"),
        "options.priority: Invalid input: expected number, received NaN"
    );
    assert_eq!(
        message("events --id t-1 --after abc"),
        "after: Invalid input: expected number, received NaN"
    );
}

#[test]
fn wait_gets_the_long_timeout_the_tasks_wait_gets() {
    assert!(timeout_for("dispatch.wait") > Duration::from_secs(3000));
    assert_eq!(timeout_for("dispatch.wait"), timeout_for("task.wait"));
}

#[test]
fn the_tree_prints_one_indented_line_per_step_and_the_totals() {
    let tree = json!({"nodes": [
        {"taskId": "t-1", "depth": 0, "state": "running", "title": "lead", "model": null},
        {"taskId": "t-2", "depth": 1, "state": "queued", "title": "child", "model": "opus"},
        {"taskId": "t-3", "depth": 2, "state": "done", "title": "leaf", "model": ""}],
        "totals": {"tasks": 3, "running": 1, "queued": 1}});
    assert_eq!(
        tree_text(&tree),
        "t-1 running lead\n  t-2 queued child [opus]\n    t-3 done leaf\nTotal 3, running 1, queued 1"
    );
}

#[test]
fn the_preview_prints_the_choices_or_the_reason_there_are_none() {
    let ranked = json!({"engine": {"id": "ladder", "version": 1}, "validation": "valid",
        "proposal": {"state": "ranked", "step": "default",
            "choices": [{"id": "claude-code", "reason": "first"}, {"id": "codex", "reason": "next"}]},
        "recommendedAction": "run",
        "excluded": [{"id": "cursor", "reason": "signed out"}],
        "uncertainty": ["Preview uses cached observations."]});
    assert_eq!(
        preview_text(&ranked),
        "Engine: ladder@1 (valid)\nStep: default\n1. claude-code: first\n2. codex: next\nExcluded cursor: signed out\nPreview uses cached observations."
    );
    let none = json!({"engine": {"id": "ladder", "version": 1}, "validation": "valid",
        "proposal": {"state": "none"}, "recommendedAction": "queue",
        "excluded": [], "uncertainty": []});
    assert_eq!(
        preview_text(&none),
        "Engine: ladder@1 (valid)\nqueue: Decision engine did not return a valid proposal"
    );
    let reason = json!({"engine": {"id": "ladder", "version": 1}, "validation": "valid",
        "proposal": {"state": "none", "reason": "No candidates"}, "recommendedAction": "queue",
        "excluded": [], "uncertainty": []});
    assert!(preview_text(&reason).ends_with("queue: No candidates"));
}
