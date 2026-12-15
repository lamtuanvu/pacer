#![allow(clippy::unwrap_used)]
//! S1.16 step 1: `status`, `tasks`, `limits` and `route` through the real binary with the core
//! off, against a running service in a temporary home on its own port.
use pacer_acceptance::{Opts, Recipe, Sandbox};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn sandbox() -> (Sandbox, pacer_acceptance::Service) {
    let mut sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    sb.stub("claude", Recipe::Ok);
    sb.stub("codex", Recipe::Ok);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service)
}

fn json_of(out: &pacer_acceptance::Output) -> Value {
    serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

#[test]
fn status_answers_text_and_json_instead_of_exiting_69() {
    let (sb, _service) = sandbox();
    let text = sb.cli(&["status"]);
    assert_eq!(text.code, 0, "{}", text.stderr);
    // The text the TypeScript CLI printed for the same home.
    let golden = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test/fixtures/cli-loop/status-text.txt"
    ))
    .unwrap();
    assert_eq!(text.stdout, golden);
    assert!(text.stdout.contains("Mode: NORMAL"), "{}", text.stdout);
    assert!(text.stdout.contains("Pace clock:"), "{}", text.stdout);
    let out = sb.cli(&["status", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let status = json_of(&out);
    assert_eq!(status["planner"], "claude-code");
    assert!(status["providers"].is_array() || status["accounts"].is_array());
    let both = sb.cli(&["status", "--json", "--hook", "codex"]);
    assert_eq!(both.code, 2);
    assert!(both.stderr.contains("give only one of"), "{}", both.stderr);
    let bad = sb.cli(&["status", "--bogus"]);
    assert_eq!(bad.code, 2);
    assert!(bad.stderr.contains("usage: pacer status"), "{}", bad.stderr);
}

#[test]
fn tasks_lists_and_shows_one_task() {
    let (sb, service) = sandbox();
    let empty = sb.cli(&["tasks"]);
    assert_eq!((empty.code, empty.stdout.trim()), (0, "no tasks yet"));
    let reply = sb.http(
        &service,
        "task.delegate",
        json!({"goal": "say hello", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let list = sb.cli(&["tasks"]);
    assert_eq!(list.code, 0, "{}", list.stderr);
    assert!(list.stdout.starts_with(&id), "{}", list.stdout);
    assert!(list.stdout.contains("say hello"), "{}", list.stdout);
    // `--json` is the TypeScript summary: a bare array, one object for one task.
    let all = json_of(&sb.cli(&["tasks", "--all", "--json"]));
    assert_eq!(all[0]["task_id"], id.as_str());
    assert!(all[0]["attempts"].is_array() && all[0].get("result").is_some());
    let one_json = json_of(&sb.cli(&["tasks", &id, "--json"]));
    assert_eq!(one_json["task_id"], id.as_str());
    assert_eq!(one_json["goal"], "say hello");
    let one = sb.cli(&["tasks", &id]);
    assert_eq!(one.code, 0, "{}", one.stderr);
    assert!(one.stdout.contains("goal: say hello"), "{}", one.stdout);
    assert!(one.stdout.contains("repo: "), "{}", one.stdout);
    let missing = sb.cli(&["tasks", "t-none"]);
    assert_eq!(missing.code, 2);
}

#[test]
fn limits_check_and_refresh() {
    let (sb, _service) = sandbox();
    let check = sb.cli(&["limits", "check"]);
    assert_eq!(check.code, 0, "{}", check.stderr);
    assert!(
        check.stdout.contains("claude (claude) ·"),
        "{}",
        check.stdout
    );
    let rows = json_of(&sb.cli(&["limits", "check", "--json"]));
    assert_eq!(rows[0]["account"], "claude");
    let refresh = sb.cli(&["limits", "refresh", "claude"]);
    assert_eq!(refresh.code, 0, "{}", refresh.stderr);
    assert!(refresh.stdout.starts_with("claude: "), "{}", refresh.stdout);
    let usage = sb.cli(&["limits", "bogus"]);
    assert_eq!(usage.code, 2);
    assert!(
        usage.stderr.contains("usage: pacer limits"),
        "{}",
        usage.stderr
    );
}

#[test]
fn route_prints_the_order_and_the_exclusions() {
    let (mut sb, _service) = sandbox();
    // dispatch.explain still forwards to the core until step 15.3 makes it native.
    sb.allow_core_reach("dispatch.explain");
    let out = sb.cli(&["route"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.contains("1. codex") || out.stdout.contains("no executor available"),
        "{}",
        out.stdout
    );
    let json = json_of(&sb.cli(&["route", "--json"]));
    assert!(json["ranked"].is_array());
    let explain = sb.cli(&["route", "--explain"]);
    assert_eq!(explain.code, 2);
    assert!(
        explain.stderr.contains("--explain needs --goal"),
        "{}",
        explain.stderr
    );
    // dispatch.explain is a stub until step 15.3: its error prints cleanly with the TypeScript
    // exit code (2).
    let stub = sb.cli(&["route", "--explain", "--goal", "fix the build"]);
    assert_eq!(stub.code, 2, "{}", stub.stderr);
    assert!(!stub.stderr.trim().is_empty() && stub.stdout.is_empty());
}

#[test]
fn without_a_service_the_verbs_report_it_instead_of_the_69_refusal() {
    let mut sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    sb.set_env("PACER_PORT", "9");
    let out = sb.cli(&["status", "--json"]);
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert_ne!(out.code, 69);
    assert!(
        !out.stderr.contains("not available in this build"),
        "{}",
        out.stderr
    );
}
