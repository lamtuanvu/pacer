#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.15 step 1: with the core off and the attempt runner selected, `serve` really runs delegated
//! tasks and `task.stop` is native on both doors. The harness binary is a `test-seams` build, so
//! the attempt runner is selected with the `.test-launch-real` marker; a release build selects it
//! unconditionally (proved by the `drain_loop` unit tests and the live run). Stub agents are
//! first on `PATH`; `HOME` and `PACER_HOME` are temporary; the core tripwire must never run.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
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

fn claude(sb: &Sandbox, scenario: &Scenario) -> PathBuf {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("claude-starts").join("starts.log");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) echo start >> '{}'; PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            starts.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    starts
}

fn starts(file: &PathBuf) -> usize {
    fs::read_to_string(file).map_or(0, |t| t.lines().count())
}

fn params(sb: &Sandbox) -> Value {
    json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
        "difficulty": "simple", "force": true})
}

fn delegate_http(sb: &Sandbox, service: &Service) -> String {
    let reply = sb.http(service, "task.delegate", params(sb));
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn delegate_stdio(sb: &Sandbox) -> String {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("task.delegate", params(sb));
    assert!(reply["error"].is_null(), "{reply}");
    let id = reply["result"]["task_id"].as_str().unwrap().to_owned();
    assert_eq!(rpc.finish(), Some(0));
    id
}

fn task(sb: &Sandbox, service: &Service, id: &str) -> Value {
    sb.http(service, "task.get", json!({"id": id})).json()["result"].clone()
}

fn settled(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let done = |t: &Value| {
        matches!(
            t["state"].as_str(),
            Some("done" | "partial" | "failed" | "limit" | "stopped")
        )
    };
    assert!(
        sb.wait_until(WAIT, || done(&task(sb, service, id))),
        "never settled: {}",
        task(sb, service, id)
    );
    task(sb, service, id)
}

fn run_dir(sb: &Sandbox, id: &str) -> PathBuf {
    sb.pacer_home().join("runs").join(id).join("1")
}

fn pid_of(dir: &std::path::Path, name: &str) -> Option<u32> {
    fs::read_to_string(dir.join(name))
        .ok()
        .and_then(|t| t.trim().parse().ok())
}

fn child_pgid(dir: &std::path::Path) -> Option<u32> {
    let text = fs::read_to_string(dir.join("child")).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["pgid"]
        .as_u64()
        .map(|p| p as u32)
}

fn turn_sent(sb: &Sandbox, id: &str) -> bool {
    fs::read_to_string(run_dir(sb, id).join("protocol.jsonl"))
        .is_ok_and(|journal| journal.contains("\"user\""))
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn quick() -> Scenario {
    Scenario {
        turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
        ..Scenario::default()
    }
}

fn slow() -> Scenario {
    Scenario {
        turns: vec![vec![Act::WaitInterrupt, Act::text("stopped")]],
        ..Scenario::default()
    }
}

fn assert_done_with_run_files(sb: &Sandbox, service: &Service, id: &str, log: &PathBuf) {
    let t = settled(sb, service, id);
    assert_eq!(t["state"], "done", "{t}");
    let dir = run_dir(sb, id);
    assert!(dir.join("launch.json").exists(), "no launch.json");
    assert!(dir.join("protocol.jsonl").exists(), "no protocol.jsonl");
    assert_eq!(starts(log), 1, "{t}");
    quiet(sb);
}

#[test]
fn a_delegate_over_http_runs_to_done() {
    let sb = setup();
    let log = claude(&sb, &quick());
    let service = sb.serve();
    let id = delegate_http(&sb, &service);
    assert_done_with_run_files(&sb, &service, &id, &log);
}

#[test]
fn a_delegate_over_stdio_runs_to_done() {
    let sb = setup();
    let log = claude(&sb, &quick());
    let service = sb.serve();
    let id = delegate_stdio(&sb);
    assert_done_with_run_files(&sb, &service, &id, &log);
}

fn assert_stopped(sb: &Sandbox, service: &Service, id: &str, stop: impl FnOnce() -> Value) {
    let dir = run_dir(sb, id);
    assert!(sb.wait_until(WAIT, || turn_sent(sb, id)), "no turn sent");
    let wrapper = pid_of(&dir, "pid").unwrap();
    let child = child_pgid(&dir).expect("the agent's group was recorded");
    let reply = stop();
    assert!(reply["error"].is_null(), "{reply}");
    let t = settled(sb, service, id);
    assert_eq!(t["state"], "stopped", "{t}");
    assert!(
        sb.wait_until(Duration::from_secs(15), || sb
            .group_processes(wrapper)
            .is_empty()),
        "wrapper still there"
    );
    assert!(sb.group_processes(child).is_empty(), "agent still there");
    quiet(sb);
}

#[test]
fn task_stop_over_http_settles_stopped_with_the_agent_gone() {
    let sb = setup();
    let log = claude(&sb, &slow());
    let service = sb.serve();
    let id = delegate_http(&sb, &service);
    assert_stopped(&sb, &service, &id, || {
        let reply = sb.http(&service, "task.stop", json!({"id": id}));
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.json()
    });
    assert_eq!(starts(&log), 1);
}

#[test]
fn task_stop_over_stdio_settles_stopped_with_the_agent_gone() {
    let sb = setup();
    let log = claude(&sb, &slow());
    let service = sb.serve();
    let id = delegate_http(&sb, &service);
    assert_stopped(&sb, &service, &id, || {
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        let reply = rpc.call("task.stop", json!({"id": id}));
        assert_eq!(rpc.finish(), Some(0));
        reply
    });
    assert_eq!(starts(&log), 1);
}

/// Q7 (undecided): with no service running, a stdio stop only records the request.
#[test]
fn task_stop_over_stdio_with_no_service_only_records_the_stop() {
    let sb = setup();
    claude(&sb, &slow());
    let id = delegate_stdio(&sb);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("task.stop", json!({"id": id}));
    assert_eq!(rpc.finish(), Some(0));
    assert!(reply["error"].is_null(), "{reply}");
    assert!(reply["result"].is_object(), "{reply}");
    quiet(&sb);
}

#[test]
fn the_two_doors_refuse_a_stop_without_an_id_alike() {
    let sb = setup();
    let service = sb.serve();
    let http = sb.http(&service, "task.stop", json!({}));
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let stdio = rpc.call("task.stop", json!({}));
    assert_eq!(http.status, 400, "{}", http.body);
    assert_eq!(http.json()["error"]["code"], "invalid_input");
    assert_eq!(stdio["error"]["data"]["code"], "invalid_input", "{stdio}");
    assert_eq!(http.json()["error"]["message"], stdio["error"]["message"]);
    quiet(&sb);
}

/// P6: SIGTERM of `serve` with a task running exits within 6 s and leaves the agent alive; the
/// next service adopts it and settles the task.
#[test]
fn sigterm_of_serve_leaves_the_running_agent_alive() {
    let sb = setup();
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![vec![
                Act::Sleep(5000),
                Act::text("all done"),
                Act::ok("all done"),
            ]],
            ..Scenario::default()
        },
    );
    let mut service = sb.serve();
    let id = delegate_http(&sb, &service);
    assert!(sb.wait_until(WAIT, || turn_sent(&sb, &id)), "no turn sent");
    let wrapper = pid_of(&run_dir(&sb, &id), "pid").unwrap();
    assert!(
        service.terminate(Duration::from_secs(6)).is_some(),
        "serve still running 6 s after SIGTERM"
    );
    drop(service);
    assert!(
        !sb.group_processes(wrapper).is_empty(),
        "the agent died with the service"
    );
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(starts(&log), 1, "{t}");
    quiet(&sb);
}

/// R45 on the flipped path: a task reserved when the service died is relaunched by the next
/// service, and a task queued meanwhile runs once: the drain starts nothing before recovery has
/// decided the running task, so neither agent is started twice.
#[test]
fn startup_recovery_decides_a_reserved_task_before_the_drain_launches() {
    let mut sb = setup();
    sb.set_env("PACER_TEST_PAUSE_AT", "reserve");
    sb.set_env("PACER_TEST_PAUSE_MS", "120000");
    let log = claude(&sb, &quick());
    let mut service = sb.serve();
    let first = delegate_http(&sb, &service);
    let marker = sb.pacer_home().join(".paused-reserve");
    assert!(sb.wait_until(WAIT, || marker.exists()), "never reserved");
    assert!(service.kill_hard(Duration::from_secs(10)).is_some());
    drop(service);
    let second = delegate_stdio(&sb);
    sb.unset_env("PACER_TEST_PAUSE_AT");
    sb.unset_env("PACER_TEST_PAUSE_MS");
    let service = sb.serve();
    for id in [&first, &second] {
        let t = settled(&sb, &service, id);
        assert_eq!(t["state"], "done", "{t}");
    }
    assert_eq!(starts(&log), 2, "an agent started twice or never");
    quiet(&sb);
}
