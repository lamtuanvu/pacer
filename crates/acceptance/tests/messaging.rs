#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S5.6 scenarios, with the core off: a message to a settled task starts its turn on the
//! harness session it already has; a repeated request id is one row and one turn; a message to
//! a running Codex task is steered into its live session; a service killed between a message's
//! insert and its turn start delivers it once after the restart; an enforcement identity may not
//! message; `msg.wait` answers `unavailable` when the service stops. Stub agents are first on
//! `PATH`; `launchctl` and `systemctl` are recording stubs; `HOME` and `PACER_HOME` are
//! temporary; the login shell is never read (`PACER_LOGIN_ENV=off`).
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::stubs::codex;
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), CLAUDE).unwrap();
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

/// The claude stub; every protocol start appends a line to the returned file.
fn claude(sb: &Sandbox, scenario: &Scenario) -> PathBuf {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("claude-starts").join("starts.log");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) echo \"start $*\" >> '{}'; PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            starts.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    starts
}

fn plain() -> Scenario {
    Scenario {
        turns: vec![
            vec![Act::text("first"), Act::ok("first result")],
            vec![Act::text("second"), Act::ok("second result")],
        ],
        ..Scenario::default()
    }
}

fn lines(file: &PathBuf) -> Vec<String> {
    fs::read_to_string(file)
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn delegate(sb: &Sandbox, service: &Service, goal: &str) -> String {
    let reply = sb.http(
        service,
        "task.delegate",
        json!({"goal": goal, "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn message(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| pacer_store::messages::get(&mut store, id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn turns(sb: &Sandbox, id: &str) -> i64 {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| pacer_store::messages::turns_for_task(&mut store, id).ok())
        .unwrap_or(-1)
}

fn attempts(t: &Value) -> usize {
    t["attempts"].as_array().map_or(0, Vec::len)
}

fn settled_after(sb: &Sandbox, id: &str, n: usize) -> Value {
    let done = |t: &Value| {
        matches!(
            t["state"].as_str(),
            Some("done" | "partial" | "failed" | "limit" | "stopped")
        ) && t["run"].is_null()
            && attempts(t) >= n
            // The run-end hook runs after the outcome commits; it ends the turn.
            && t["pendingTurn"].is_null()
    };
    assert!(
        sb.wait_until(WAIT, || done(&stored(sb, id))),
        "never settled: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
}

fn running(sb: &Sandbox, id: &str) -> Value {
    let live = |t: &Value| t["state"] == "running" && t["run"]["pid"].is_number();
    assert!(
        sb.wait_until(WAIT, || live(&stored(sb, id))),
        "never running: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
}

fn service_logs(sb: &Sandbox) -> String {
    let root = sb.home().parent().map(PathBuf::from).unwrap_or_default();
    let mut out = String::new();
    for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("stderr-serve") {
            let text = fs::read_to_string(entry.path()).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(25).collect();
            out += &format!(
                "--- {name}\n{}\n",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            );
        }
    }
    out
}

fn journal(sb: &Sandbox, id: &str, attempt: u32) -> String {
    fs::read_to_string(
        sb.pacer_home()
            .join("runs")
            .join(id)
            .join(attempt.to_string())
            .join("protocol.jsonl"),
    )
    .unwrap_or_default()
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn code(reply: &Value) -> String {
    reply["error"]["data"]["code"]
        .as_str()
        .or_else(|| reply["error"]["code"].as_str())
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned()
}

fn send(sb: &Sandbox, service: &Service, params: Value) -> Value {
    sb.http(service, "msg.send", params).json()
}

#[test]
fn m1_a_message_to_a_done_task_resumes_its_session_and_reports_back() {
    let sb = setup();
    let log = claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let first = settled_after(&sb, &id, 1);
    assert_eq!(first["state"], "done", "{first}");
    let session = first["harnessSession"].as_str().unwrap().to_owned();
    let reply = send(
        &sb,
        &service,
        json!({"to": format!("task:{id}"), "body": "please add a summary line"}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    // The broker can win the queue, or retry after bounded CAS contention. The assertions
    // below still require the same session, one delivered turn and one resumed attempt.
    assert!(
        matches!(
            reply["result"]["delivery"].as_str(),
            Some("turn_started" | "queued")
        ),
        "{reply}"
    );
    let sent = reply["result"]["message"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = settled_after(&sb, &id, 2);
    assert_eq!(second["state"], "done", "{second}");
    assert!(second["pendingTurn"].is_null(), "{second}");
    // The same task, on the same harness session, with the message as its turn.
    let launches = lines(&log);
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert!(launches[1].contains(&session), "not resumed: {launches:?}");
    assert!(journal(&sb, &id, 2).contains("please add a summary line"));
    let m = message(&sb, &sent);
    assert_eq!(m["status"], "delivered", "{m}");
    assert_eq!(m["turnId"], json!(format!("{id}#2.1")), "{m}");
    assert_eq!(turns(&sb, &id), 1);
    // The turn's end is reported to the task's reader and to the sender.
    let inbox = sb.http(&service, "msg.log", json!({"task": id})).json();
    let reports: Vec<&Value> = inbox["result"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == "report")
        .collect();
    let want = json!(format!("report:{id}#2.1"));
    assert!(reports.iter().any(|m| m["requestId"] == want), "{inbox}");
    drop(service);
    quiet(&sb);
}

#[test]
fn m2_a_repeated_request_id_is_one_row_and_one_turn() {
    let sb = setup();
    claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    settled_after(&sb, &id, 1);
    let params = json!({"to": format!("task:{id}"), "body": "same body", "request_id": "r-1"});
    let first = send(&sb, &service, params.clone());
    // A broker-owned retry may finish a contended queue on its next tick.
    assert!(
        matches!(
            first["result"]["delivery"].as_str(),
            Some("turn_started" | "queued")
        ),
        "{first}"
    );
    assert_eq!(first["result"]["duplicate"], false);
    let again = send(&sb, &service, params);
    assert_eq!(again["result"]["duplicate"], true, "{again}");
    assert_eq!(
        again["result"]["message"]["id"], first["result"]["message"]["id"],
        "{again}"
    );
    // A different message under the same request id is refused.
    let other = send(
        &sb,
        &service,
        json!({"to": format!("task:{id}"), "body": "another body", "request_id": "r-1"}),
    );
    assert_eq!(code(&other), "conflict", "{other}");
    // The sender never names itself, and a body past the cap is refused.
    let spoof = send(
        &sb,
        &service,
        json!({"to": format!("task:{id}"), "body": "x", "from": "human"}),
    );
    assert_eq!(code(&spoof), "invalid_input", "{spoof}");
    // Over the transport a body past the cap is refused before it is stored.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let huge = rpc.call(
        "msg.send",
        json!({"to": format!("task:{id}"), "body": "x".repeat((1 << 20) + 1)}),
    );
    assert!(
        matches!(code(&huge).as_str(), "invalid_input" | "too_large"),
        "{huge}"
    );
    drop(rpc);
    settled_after(&sb, &id, 2);
    assert_eq!(
        message(&sb, first["result"]["message"]["id"].as_str().unwrap())["status"],
        "delivered"
    );
    assert_eq!(turns(&sb, &id), 1, "one turn for one message");
    assert_eq!(attempts(&stored(&sb, &id)), 2);
    drop(service);
    quiet(&sb);
}

#[test]
fn m3_a_message_to_a_running_codex_task_waits_for_its_run_then_takes_a_turn() {
    let sb = setup();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        CLAUDE
            .replace("planner: codex", "planner: claude-code")
            .replace("claude-code: {}", "codex: {}")
            .replace("[claude-code]", "[codex]"),
    )
    .unwrap();
    let file = sb.scratch("codex-scenario").join("scenario.json");
    let stub_log = sb.scratch("codex-log").join("log.jsonl");
    fs::write(
        &file,
        codex::Scenario {
            turns: vec![vec![
                codex::Act::Sleep(4_000),
                codex::Act::text("first turn"),
            ]],
            ..codex::Scenario::default()
        }
        .to_json()
        .to_string(),
    )
    .unwrap();
    sb.stub("codex-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "codex",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  app-server) PACER_STUB_CODEX_SCENARIO='{}' PACER_STUB_LOG='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/codex-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            stub_log.display(),
            env!("CARGO_BIN_EXE_pacer-stub-codex")
        ),
    );
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    let service = sb.serve();
    let id = delegate(&sb, &service, "build the thing");
    running(&sb, &id);
    // The attempt has sent its first turn.
    assert!(
        sb.wait_until(WAIT, || journal(&sb, &id, 1).contains("turn/start")),
        "{}",
        journal(&sb, &id, 1)
    );
    // No driver steers yet (S5.6 review B2): the message waits for the run's end.
    let reply = send(
        &sb,
        &service,
        json!({"to": format!("task:{id}"), "body": "also handle the edge case"}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    assert_eq!(reply["result"]["delivery"], "queued", "{reply}");
    let sent = reply["result"]["message"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(message(&sb, &sent)["status"], "pending");
    // The run's end starts the message turn, resumed on the same thread.
    let task = settled_after(&sb, &id, 2);
    assert_eq!(task["state"], "done", "{task}\n{}", service_logs(&sb));
    let m = message(&sb, &sent);
    assert_eq!(m["status"], "delivered", "{m}");
    assert_eq!(m["turnId"], json!(format!("{id}#2.1")), "{m}");
    assert!(journal(&sb, &id, 2).contains("also handle the edge case"));
    // Attempt 1 sent exactly one turn: nothing was written into it mid-turn.
    assert_eq!(
        journal(&sb, &id, 1)
            .lines()
            .filter(|l| l.contains("\"turn/start\"") && l.contains("\"id\""))
            .filter(|l| l.contains("\"method\""))
            .count(),
        1,
        "{}",
        journal(&sb, &id, 1)
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn m4_a_crash_between_insert_and_turn_start_delivers_once_after_restart() {
    let mut sb = setup();
    let log = claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    settled_after(&sb, &id, 1);
    drop(service);
    // The service exits right after the row is stored, before any turn starts.
    sb.set_env("PACER_TEST_FAILPOINT", "msg.send.inserted");
    let mut crashing = sb.serve();
    let params =
        json!({"to": format!("task:{id}"), "body": "survive the crash", "request_id": "crash-1"});
    // The reply never comes: the service exits mid-request.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sb.http(&crashing, "msg.send", params.clone())
    }));
    assert!(
        sb.wait_until(Duration::from_secs(20), || crashing
            .child_mut()
            .try_wait()
            .ok()
            .flatten()
            .is_some()),
        "the failpoint did not end the service"
    );
    drop(crashing);
    assert_eq!(stored(&sb, &id)["state"], "done", "no turn started yet");
    sb.unset_env("PACER_TEST_FAILPOINT");
    let service = sb.serve();
    let second = settled_after(&sb, &id, 2);
    assert_eq!(second["state"], "done", "{second}\n{}", service_logs(&sb));
    assert_eq!(turns(&sb, &id), 1);
    assert_eq!(lines(&log).len(), 2);
    // The sender's retry finds the stored message and starts nothing more.
    let retry = send(&sb, &service, params);
    assert_eq!(retry["result"]["duplicate"], true, "{retry}");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(attempts(&stored(&sb, &id)), 2);
    assert_eq!(turns(&sb, &id), 1);
    let journal2 = journal(&sb, &id, 2);
    assert_eq!(
        journal2.matches("survive the crash").count(),
        1,
        "{journal2}"
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn m6_an_enforcement_identity_may_not_message() {
    let mut sb = setup();
    let service = sb.serve();
    sb.set_env(
        "PACER_ENFORCEMENT_TOKEN",
        &format!("pet_{}", "a".repeat(64)),
    );
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    for (op, params) in [
        ("msg.inbox", json!({})),
        ("msg.send", json!({"to": "human", "body": "hi"})),
    ] {
        let reply = rpc.call(op, params);
        assert_eq!(code(&reply), "not_allowed", "{op}: {reply}");
    }
    drop(rpc);
    // The same token as an HTTP bearer is no caller at all.
    let reply = sb.http_with_token(
        &service,
        &format!("pet_{}", "a".repeat(64)),
        "msg.inbox",
        json!({}),
    );
    assert!(
        matches!(reply.status, 401 | 403),
        "{} {}",
        reply.status,
        reply.body
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn m7_a_long_wait_answers_unavailable_when_the_service_stops() {
    let sb = setup();
    let service = sb.serve();
    let pid = service.pid;
    let (reply, stopped) = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| sb.http(&service, "msg.wait", json!({"timeout_s": 3000})));
        std::thread::sleep(Duration::from_secs(2));
        let stopped = Instant::now();
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
            nix::sys::signal::Signal::SIGTERM,
        )
        .unwrap();
        (waiter.join().unwrap(), stopped)
    });
    assert!(
        stopped.elapsed() < Duration::from_secs(10),
        "the wait held the stop"
    );
    let body = reply.json();
    assert_eq!(
        code(&body),
        "unavailable",
        "{} {}",
        reply.status,
        reply.body
    );
    drop(service);
    quiet(&sb);
}
