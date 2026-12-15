#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.16 step 2: `delegate`, `wait`, `stop` and `retry` through the real binary with the core
//! off, against a running service (stub Claude agent, real attempt runner) in a temporary home on
//! its own port. `launchctl` and `systemctl` are recording stubs; no real agent or home is used.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Output, Sandbox, Service};
use serde_json::Value;
use std::{fs, process::Stdio, time::Duration};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn home(env: &[(&str, &str)]) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    for (k, v) in env {
        sb.set_env(k, v);
    }
    fs::create_dir_all(sb.pacer_home()).unwrap();
    // Select the attempt runner; the default under test-seams only records launches.
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    let log = sb.scratch("service-manager-calls").join("calls.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
    }
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    sb
}

fn claude(sb: &Sandbox, scenario: &Scenario) {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
}

fn quick() -> Scenario {
    Scenario {
        turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
        ..Scenario::default()
    }
}

fn slow() -> Scenario {
    Scenario {
        turns: vec![vec![Act::Sleep(120_000), Act::ok("late")]],
        ..Scenario::default()
    }
}

/// A sandbox with a running service, the CLI pointed at it.
fn running(scenario: &Scenario) -> (Sandbox, Service) {
    let mut sb = home(&[]);
    claude(&sb, scenario);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service)
}

fn json_of(out: &Output) -> Value {
    serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

fn delegate_args<'a>(goal: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["delegate", "--goal", goal, "--difficulty", "simple"];
    args.extend(extra);
    args
}

fn queued_id(out: &Output) -> String {
    assert_eq!(out.code, 0, "{}", out.stderr);
    let id = out.stdout.split_whitespace().next().unwrap().to_owned();
    assert!(out.stdout.trim_end().ends_with("queued"), "{}", out.stdout);
    id
}

fn state(sb: &Sandbox, id: &str) -> String {
    let out = sb.cli(&["tasks", id, "--json"]);
    json_of(&out)["state"].as_str().unwrap().to_owned()
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn delegate_then_wait_runs_a_task_to_done() {
    let (sb, service) = running(&quick());
    let id = queued_id(&sb.cli(&delegate_args("write a note", &[])));
    let waited = sb.cli(&["wait", &id]);
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert!(
        waited
            .stdout
            .starts_with(&format!("{id}  done  executor: ")),
        "{}",
        waited.stdout
    );
    assert!(
        waited.stdout.contains("goal: write a note"),
        "{}",
        waited.stdout
    );
    assert!(waited.stdout.contains("report:\n"), "{}", waited.stdout);
    let as_json = json_of(&sb.cli(&["wait", &id, "--json", "--timeout", "30"]));
    assert_eq!(as_json["task_id"], id.as_str());
    assert_eq!(as_json["state"], "done");
    assert!(as_json["attempts"].is_array());
    drop(service);
    quiet(&sb);
}

#[test]
fn delegate_wait_prints_the_finished_task_and_exits_by_its_state() {
    let (sb, service) = running(&quick());
    let out = sb.cli(&delegate_args("write a note", &["--wait"]));
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("  done  executor: "), "{}", out.stdout);
    assert!(out.stdout.contains("repo: "), "{}", out.stdout);
    let json = sb.cli(&delegate_args("write another note", &["--wait", "--json"]));
    assert_eq!(json.code, 0, "{}", json.stderr);
    let task = json_of(&json);
    assert_eq!(task["state"], "done");
    assert_eq!(task["brief"]["goal"], "write another note");
    // The stored record, as the TypeScript CLI printed it.
    assert!(
        task["id"].is_string()
            && task["createdAt"].is_number()
            && task.get("callerReach").is_none()
    );
    // Absent fields are left out and whole numbers print as integers, as JSON.stringify did.
    assert!(task.get("kind").is_none() && task.get("requestedExecutor").is_none());
    assert!(
        !json.stdout.contains(".0,") && task.as_object().unwrap().values().all(|v| !v.is_null()),
        "{}",
        json.stdout
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn a_failed_task_makes_delegate_wait_exit_one() {
    let (sb, service) = running(&Scenario {
        turns: vec![vec![Act::error("boom")]],
        exit_code: 1,
        ..Scenario::default()
    });
    let out = sb.cli(&delegate_args("break it", &["--wait", "--json"]));
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert_ne!(json_of(&out)["state"], "done");
    drop(service);
}

#[test]
fn wait_times_out_with_exit_two_then_stop_and_retry_work() {
    let (sb, service) = running(&slow());
    let id = queued_id(&sb.cli(&delegate_args("a long job", &[])));
    let waited = sb.cli(&["wait", &id, "--timeout", "1"]);
    assert_eq!(waited.code, 2, "{}", waited.stderr);
    assert!(waited.stdout.starts_with(&id), "{}", waited.stdout);
    assert!(
        !waited.stdout.contains("  done  "),
        "settled: {}",
        waited.stdout
    );
    let timed_json = sb.cli(&["wait", &id, "--timeout", "1", "--json"]);
    assert_eq!(timed_json.code, 2);
    assert_eq!(json_of(&timed_json)["task_id"], id.as_str());
    let stopped = sb.cli(&["stop", &id]);
    assert_eq!(stopped.code, 0, "{}", stopped.stderr);
    assert!(
        stopped.stdout.starts_with(&format!("{id} ")),
        "{}",
        stopped.stdout
    );
    let settled = sb.cli(&["wait", &id, "--timeout", "60"]);
    assert_eq!(settled.code, 0, "{}", settled.stderr);
    assert!(settled.stdout.contains("  stopped  "), "{}", settled.stdout);
    let stop_json = sb.cli(&["stop", &id, "--json"]);
    assert_eq!(stop_json.code, 0, "{}", stop_json.stderr);
    assert_eq!(json_of(&stop_json)["state"], "stopped");
    // The stored brief starts again as a new task.
    let retried = sb.cli(&["retry", &id]);
    assert_eq!(retried.code, 0, "{}", retried.stderr);
    let new_id = retried.stdout.split_whitespace().next().unwrap().to_owned();
    assert_ne!(new_id, id);
    assert_eq!(
        retried.stdout.trim_end(),
        format!("{new_id} queued (retry of {id})")
    );
    assert!(sb.wait_until(WAIT, || state(&sb, &new_id) != "stopped"));
    let stop_new = sb.cli(&["stop", &new_id]);
    assert_eq!(stop_new.code, 0, "{}", stop_new.stderr);
    assert!(sb.wait_until(WAIT, || state(&sb, &new_id) == "stopped"));
    let again = sb.cli(&["retry", &new_id, "--json"]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    let retry = json_of(&again);
    assert_eq!(retry["goal"], "a long job");
    assert!(retry["task_id"].as_str().is_some_and(|t| t != new_id));
    let last = retry["task_id"].as_str().unwrap().to_owned();
    assert_eq!(sb.cli(&["stop", &last]).code, 0);
    drop(service);
}

#[test]
fn lifecycle_verbs_report_unknown_tasks_and_bad_arguments() {
    let (sb, service) = running(&quick());
    for verb in ["wait", "stop", "retry"] {
        let out = sb.cli(&[verb, "t-none"]);
        assert_eq!(out.code, 2, "{verb}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{verb}: {}", out.stdout);
        assert!(out.stderr.starts_with("pacer: "), "{verb}: {}", out.stderr);
        let missing = sb.cli(&[verb]);
        assert_eq!(missing.code, 2, "{verb}");
        assert!(
            missing.stderr.contains(&format!("usage: pacer {verb}")),
            "{}",
            missing.stderr
        );
    }
    for bad in ["0", "3001", "soon"] {
        let out = sb.cli(&["wait", "t-1", "--timeout", bad]);
        assert_eq!(out.code, 2, "{bad}");
        assert!(out.stderr.contains("usage: pacer wait"), "{}", out.stderr);
    }
    let nan = sb.cli(&delegate_args("x", &["--timeout-min", "soon"]));
    assert_eq!(nan.code, 2);
    assert!(
        nan.stderr
            .contains("timeout_min: Invalid input: expected number, received NaN"),
        "{}",
        nan.stderr
    );
    let kind = sb.cli(&delegate_args("x", &["--kind", "featur"]));
    assert_eq!(kind.code, 2);
    assert!(
        kind.stderr.contains("did you mean \"feature\"?"),
        "{}",
        kind.stderr
    );
    let bad_difficulty = sb.cli(&["delegate", "--goal", "x", "--difficulty", "huge"]);
    assert_eq!(bad_difficulty.code, 2, "{}", bad_difficulty.stderr);
    let flag = sb.cli(&["delegate", "--bogus"]);
    assert_eq!(flag.code, 2);
    let no_goal = sb.cli(&["delegate", "--difficulty", "simple"]);
    assert_eq!(no_goal.code, 2, "{}", no_goal.stderr);
    drop(service);
}

#[test]
fn delegate_reads_a_brief_file_and_stdin_and_applies_the_flags() {
    let (sb, service) = running(&slow());
    let brief = sb.scratch("briefs").join("brief.json");
    fs::write(
        &brief,
        r#"{"goal":"from the file","difficulty":"simple","kind":"docs"}"#,
    )
    .unwrap();
    let from_file = sb.cli(&[
        "delegate",
        "--brief-file",
        brief.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(from_file.code, 0, "{}", from_file.stderr);
    let task = json_of(&from_file);
    assert_eq!(task["brief"]["goal"], "from the file");
    assert_eq!(task["kind"], "docs");
    // A flag overrides the file, and an alias names its kind.
    let over = sb.cli(&[
        "delegate",
        "--brief-file",
        brief.to_str().unwrap(),
        "--goal",
        "flag wins",
        "--kind",
        "fix",
        "--json",
    ]);
    assert_eq!(over.code, 0, "{}", over.stderr);
    let over = json_of(&over);
    assert_eq!(
        (over["brief"]["goal"].as_str(), over["kind"].as_str()),
        (Some("flag wins"), Some("debug"))
    );
    let piped = sb.cli_with_input(
        &["delegate", "--brief-file", "-", "--force", "--json"],
        Stdio::from(fs::File::open(&brief).unwrap()),
    );
    assert_eq!(piped.code, 0, "{}", piped.stderr);
    // The same brief twice is refused unless it is forced.
    let first = sb.cli(&delegate_args("twice", &[]));
    assert_eq!(first.code, 0, "{}", first.stderr);
    let second = sb.cli(&delegate_args("twice", &[]));
    assert_eq!(second.code, 2, "{}", second.stderr);
    assert!(
        second.stderr.contains("already active"),
        "{}",
        second.stderr
    );
    let forced = sb.cli(&delegate_args("twice", &["--force"]));
    assert_eq!(forced.code, 0, "{}", forced.stderr);
    let bad = sb.cli(&["delegate", "--brief-file", "/nonexistent/brief.json"]);
    assert_eq!(bad.code, 2);
    let array = sb.scratch("briefs").join("array.json");
    fs::write(&array, "[1]").unwrap();
    let not_object = sb.cli(&["delegate", "--brief-file", array.to_str().unwrap()]);
    assert_eq!(not_object.code, 2);
    assert!(
        not_object.stderr.contains("brief must be a JSON object"),
        "{}",
        not_object.stderr
    );
    // A missing difficulty is warned about on the error stream, as the TypeScript CLI did.
    let warned = sb.cli(&["delegate", "--goal", "no difficulty"]);
    assert_eq!(warned.code, 0, "{}", warned.stderr);
    assert!(
        warned.stderr.contains("difficulty_missing"),
        "{}",
        warned.stderr
    );
    drop(service);
}

#[test]
fn with_no_service_delegate_wait_fails_fast_and_creates_nothing() {
    let mut sb = home(&[]);
    claude(&sb, &quick());
    sb.set_env("PACER_API", "inprocess");
    let started = std::time::Instant::now();
    let out = sb.cli(&delegate_args("never starts", &["--wait"]));
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stdout.is_empty(), "{}", out.stdout);
    assert!(out.stderr.contains("service_not_running"), "{}", out.stderr);
    assert!(started.elapsed() < Duration::from_secs(20));
    // Nothing was recorded: a service started on the same home lists no task.
    let service = sb.serve();
    sb.unset_env("PACER_API");
    sb.set_env("PACER_PORT", &service.port.to_string());
    let none = sb.cli(&["tasks"]);
    assert_eq!(none.stdout.trim(), "no tasks yet", "{}", none.stderr);
    drop(service);
    sb.unset_env("PACER_PORT");
    sb.set_env("PACER_API", "inprocess");
    // A selected port nobody listens on is the same failure for `--wait`.
    let mut dead = home(&[]);
    dead.set_env("PACER_PORT", "9");
    let unreachable = dead.cli(&delegate_args("never starts", &["--wait", "--json"]));
    assert_eq!(unreachable.code, 1, "{}", unreachable.stderr);
    assert!(
        unreachable.stderr.contains("service_not_running"),
        "{}",
        unreachable.stderr
    );
    // A delegation or a retry is carried out by the service, so it fails the same way.
    for args in [delegate_args("starts later", &[]), vec!["retry", "t-none"]] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 1, "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{}", out.stdout);
        assert!(out.stderr.contains("service_not_running"), "{}", out.stderr);
    }
    // Tasks the service already holds: a settled one reads without it, a running one has
    // nobody to wait for, and stopping it needs the service that holds its executor.
    let mut sb = home(&[]);
    claude(&sb, &quick());
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let done = queued_id(&sb.cli(&delegate_args("finishes", &[])));
    assert_eq!(sb.cli(&["wait", &done]).code, 0);
    claude(&sb, &slow());
    let running = queued_id(&sb.cli(&delegate_args("keeps going", &[])));
    assert!(sb.wait_until(WAIT, || state(&sb, &running) == "running"));
    drop(service);
    sb.unset_env("PACER_PORT");
    sb.set_env("PACER_API", "inprocess");
    let read = sb.cli(&["wait", &done]);
    assert_eq!(read.code, 0, "{}", read.stderr);
    assert!(read.stdout.contains("  done  "), "{}", read.stdout);
    let waited = sb.cli(&["wait", &running]);
    assert_eq!(waited.code, 1, "{}", waited.stderr);
    assert!(
        waited.stderr.contains("service_not_running"),
        "{}",
        waited.stderr
    );
    let stopped = sb.cli(&["stop", &running]);
    assert_eq!(stopped.code, 1, "{}", stopped.stderr);
    assert!(
        stopped.stderr.contains("service_not_running"),
        "{}",
        stopped.stderr
    );
    quiet(&sb);
}

#[test]
fn executors_cannot_delegate_retry_or_reach_the_service_without_a_grant() {
    let (mut sb, service) = running(&quick());
    let id = queued_id(&sb.cli(&delegate_args("before the role", &[])));
    sb.set_env("PACER_ROLE", "executor");
    let refusal = "pacer executors cannot delegate onward";
    for args in [
        delegate_args("not allowed", &[]),
        delegate_args("not allowed", &["--wait"]),
        vec!["retry", &id],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{args:?}: {}", out.stdout);
        assert!(out.stderr.contains(refusal), "{args:?}: {}", out.stderr);
    }
    for args in [vec!["wait", id.as_str()], vec!["stop", id.as_str()]] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr
                .contains("Executor client requires a scoped work grant"),
            "{args:?}: {}",
            out.stderr
        );
    }
    // The refusal also holds from inside a task worktree with no role set.
    sb.unset_env("PACER_ROLE");
    sb.set_env("PACER_ROLE", "orchestrator");
    let orchestrator = sb.cli(&delegate_args("not allowed", &[]));
    assert_eq!(orchestrator.code, 2, "{}", orchestrator.stderr);
    assert!(
        orchestrator
            .stderr
            .contains("orchestrator role only allows"),
        "{}",
        orchestrator.stderr
    );
    let no_grant = sb.cli(&["stop", &id]);
    assert_eq!(no_grant.code, 2, "{}", no_grant.stderr);
    assert!(
        no_grant.stderr.contains("requires a live PACER_RUN_GRANT"),
        "{}",
        no_grant.stderr
    );
    sb.unset_env("PACER_ROLE");
    sb.set_env("PACER_WORK_GRANT", "pwg_x");
    for args in [
        delegate_args("x", &[]),
        vec!["stop", "t-1"],
        vec!["retry", "t-1"],
        vec!["wait", "t-1"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr
                .contains("work grants only allow scoped dispatch commands"),
            "{}",
            out.stderr
        );
    }
    drop(service);
}
