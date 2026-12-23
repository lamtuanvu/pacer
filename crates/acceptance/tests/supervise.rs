#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.10 scenarios: supervision, recovery and stop of attempts, with the core off. A service is
//! crashed (SIGKILL) inside each write-ahead window, or its wrapper is killed, and the next
//! service must settle the task with exactly one agent start. Stub agents are first on `PATH`;
//! `launchctl` and `systemctl` are recording stubs; `HOME` and `PACER_HOME` are temporary. The
//! `PACER_TEST_PAUSE_*` seams hold a launch inside a window so the crash lands there.
//!
//! Not covered here (S1.11): answering a question that is still open after a restart; the
//! question stays on the task until then.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn setup(env: &[(&str, &str)]) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    for (k, v) in env {
        sb.set_env(k, v);
    }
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

/// The claude stub for protocol sessions; every start appends a line to the returned file.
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
        "never settled: {}\n{}",
        task(sb, service, id),
        service_logs(sb)
    );
    task(sb, service, id)
}

/// The tail of every service log of the sandbox, for a failure message.
/// Whether the record of the running attempt holds the harness session (what a stop reply shows).
fn session_recorded(sb: &Sandbox, id: &str) -> bool {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .is_some_and(|t| t["pendingAttempt"]["harnessSession"].is_string())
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

fn run_dir(sb: &Sandbox, id: &str) -> PathBuf {
    sb.pacer_home().join("runs").join(id).join("1")
}

fn pid_of(dir: &std::path::Path, name: &str) -> Option<u32> {
    fs::read_to_string(dir.join(name))
        .ok()
        .and_then(|t| t.trim().parse().ok())
}

/// The agent's process group, from the wrapper's `child` record (JSON: `{pid,pgid,birth,at}`).
fn child_pgid(dir: &std::path::Path) -> Option<u32> {
    let text = fs::read_to_string(dir.join("child")).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["pgid"]
        .as_u64()
        .map(|p| p as u32)
}

/// What is left in process group `pgid`, with each process's state (`ps -g`). A zombie is a
/// process that has ended and is only waiting for its parent to collect it.
fn group_left(pgid: u32) -> Vec<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,pgid=,stat=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_whitespace()
                .nth(1)
                .and_then(|g| g.parse::<u32>().ok())
                == Some(pgid)
        })
        .map(str::to_owned)
        .collect()
}

/// Waits for the group to be gone (a zombie is collected by its parent within moments) and says
/// what was left when it is not.
fn assert_group_gone(sb: &Sandbox, pgid: u32, what: &str) {
    assert!(
        sb.wait_until(Duration::from_secs(15), || group_left(pgid).is_empty()),
        "{what} still there: {:?}",
        group_left(pgid)
    );
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn crash(service: &mut Service) {
    assert!(
        service.kill_hard(Duration::from_secs(10)).is_some(),
        "the service did not die"
    );
}

fn sigkill(pid: u32) {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGKILL);
}

fn long_turn(sleep_ms: u64) -> Scenario {
    Scenario {
        turns: vec![vec![
            Act::Sleep(sleep_ms),
            Act::text("all done"),
            Act::ok("all done"),
        ]],
        ..Scenario::default()
    }
}

fn no_lease(sb: &Sandbox) {
    assert!(
        sb.wait_until(WAIT, || pacer_admission::lease_count(&sb.pacer_home())
            .unwrap()
            == 0),
        "a lease outlived the task: {} lease(s) left\n{}",
        pacer_admission::lease_count(&sb.pacer_home()).unwrap_or(0),
        service_logs(sb)
    );
}

/// A pause seam holds the launch inside one write-ahead window; the service is crashed there,
/// restarted with the seam off, and the task must finish with exactly one agent start.
fn crash_in_window(at: &str) -> (Sandbox, Value, usize) {
    let mut sb = setup(&[
        ("PACER_TEST_PAUSE_AT", at),
        ("PACER_TEST_PAUSE_MS", "120000"),
    ]);
    let log = claude(&sb, &long_turn(1500));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let marker = sb.pacer_home().join(format!(".paused-{at}"));
    assert!(
        sb.wait_until(WAIT, || marker.exists()),
        "never reached {at}"
    );
    crash(&mut service);
    drop(service);
    sb.unset_env("PACER_TEST_PAUSE_AT");
    sb.unset_env("PACER_TEST_PAUSE_MS");
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    no_lease(&sb);
    drop(service);
    quiet(&sb);
    let n = starts(&log);
    (sb, t, n)
}

#[test]
fn x1_a_crash_after_the_reserve_relaunches_with_one_agent() {
    let (_sb, t, n) = crash_in_window("reserve");
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(n, 1, "{t}");
}

#[test]
fn x1_a_crash_after_the_run_dir_is_prepared_relaunches_with_one_agent() {
    let (_sb, t, n) = crash_in_window("prepared");
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(n, 1, "{t}");
}

#[test]
fn x2_a_crash_after_spawn_before_the_pid_is_recorded_adopts_the_one_agent() {
    let (_sb, t, n) = crash_in_window("spawned");
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(n, 1, "{t}");
}

#[test]
fn v1_a_restart_while_the_agent_runs_reattaches_and_settles_once() {
    let mut sb = setup(&[]);
    let log = claude(&sb, &long_turn(6000));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(dir.join("protocol.jsonl"))
            .is_ok_and(|j| j.contains("\"user\""))),
        "the turn was never sent"
    );
    let wrapper = pid_of(&dir, "pid").unwrap();
    crash(&mut service);
    drop(service);
    assert!(
        !sb.group_processes(wrapper).is_empty(),
        "the wrapper died with the service"
    );
    sb.unset_env("PACER_TEST_PAUSE_AT");
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["attempts"].as_array().unwrap().len(), 1, "{t}");
    assert_eq!(starts(&log), 1, "a second agent started: {t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

#[test]
fn v2_a_wrapper_killed_mid_turn_settles_lost_with_its_agent_group_gone() {
    let sb = setup(&[]);
    let log = claude(&sb, &long_turn(60_000));
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(dir.join("protocol.jsonl"))
            .is_ok_and(|j| j.contains("\"user\""))),
        "the turn was never sent"
    );
    let wrapper = pid_of(&dir, "pid").unwrap();
    let child = child_pgid(&dir);
    sigkill(wrapper);
    let t = settled(&sb, &service, &id);
    assert!(
        matches!(t["state"].as_str(), Some("failed" | "partial")),
        "{t}"
    );
    assert_eq!(t["attempts"][0]["exitCode"], 137, "{t}");
    assert_group_gone(&sb, wrapper, "wrapper");
    let child = child.expect("the agent's group was recorded");
    assert!(
        sb.wait_until(WAIT, || sb.group_processes(child).is_empty()),
        "the agent's group outlived its attempt"
    );
    assert_eq!(starts(&log), 1, "a second agent started: {t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

#[test]
fn v3_stop_interrupts_first_then_settles_stopped_with_everything_gone() {
    let sb = setup(&[]);
    let scenario = Scenario {
        turns: vec![vec![Act::WaitInterrupt, Act::text("stopped")]],
        ..Scenario::default()
    };
    let log = claude(&sb, &scenario);
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(dir.join("protocol.jsonl"))
            .is_ok_and(|j| j.contains("\"user\""))),
        "the turn was never sent"
    );
    // The agent's `system/init` (which carries the session id) is folded by the tracker a moment
    // after the turn line: wait until the record has it, so the stop reply has a session to show.
    assert!(
        sb.wait_until(WAIT, || session_recorded(&sb, &id)),
        "the session was never recorded: {}",
        service_logs(&sb)
    );
    let wrapper = pid_of(&dir, "pid").unwrap();
    let child = child_pgid(&dir);
    let reply = sb.http(&service, "task.stop", json!({"id": id}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    // FIX14: the stop reply carries the attempt that was running, with its phase and session.
    let attempt = &reply.json()["result"]["current_attempt"];
    assert_eq!(attempt["executor"], "claude-code", "{}", reply.body);
    assert!(attempt["harness_session"].is_string(), "{}", reply.body);
    assert!(attempt["phase"].is_string(), "{}", reply.body);
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "stopped", "{t}");
    let journal = fs::read_to_string(dir.join("protocol.jsonl")).unwrap_or_default();
    assert!(journal.contains("interrupt"), "no interrupt was sent first");
    assert_group_gone(&sb, wrapper, "wrapper");
    let child = child.expect("the agent's group was recorded");
    assert!(sb.group_processes(child).is_empty(), "agent still there");
    assert_eq!(starts(&log), 1, "{t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// The stop lands after the turn went out but before the agent's `system/init` is folded: the
/// reply has no session yet, and the task still settles `stopped` with everything gone.
#[test]
fn v3_a_stop_before_init_replies_without_a_session_and_still_settles_stopped() {
    let sb = setup(&[]);
    let scenario = Scenario {
        turns: vec![vec![Act::WaitInterrupt, Act::text("stopped")]],
        init_delay_ms: 4000,
        ..Scenario::default()
    };
    let log = claude(&sb, &scenario);
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(dir.join("protocol.jsonl"))
            .is_ok_and(|j| j.contains("\"user\""))),
        "the turn was never sent"
    );
    let wrapper = pid_of(&dir, "pid").unwrap();
    let reply = sb.http(&service, "task.stop", json!({"id": id}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let attempt = &reply.json()["result"]["current_attempt"];
    assert!(attempt["harness_session"].is_null(), "{}", reply.body);
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "stopped", "{t}");
    assert_group_gone(&sb, wrapper, "wrapper");
    assert_eq!(starts(&log), 1, "{t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// A lease release that fails is retried, and the failure is logged: two injected failures are
/// followed by a release that works.
#[test]
fn l1_a_failed_lease_release_is_retried() {
    let sb = setup(&[("PACER_TEST_FINISH_FAILS", "2")]);
    let log = claude(&sb, &Scenario::default());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    no_lease(&sb);
    assert_eq!(starts(&log), 1, "{t}");
    drop(service);
    quiet(&sb);
}

/// Every try fails (more injected failures than tries): the final error is logged with the task
/// and the lease, and the lease stays held. Its holder is this live service, so admission's
/// liveness rule does not free it; only a restart (or the holder's end) does.
#[test]
fn l2_a_lease_that_cannot_be_released_is_logged_and_stays_held() {
    let sb = setup(&[("PACER_TEST_FINISH_FAILS", "5")]);
    let log = claude(&sb, &Scenario::default());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    let logged = |s: &str| s.contains("failed after 5 tries: injected release failure");
    assert!(
        sb.wait_until(WAIT, || logged(&service_logs(&sb))),
        "the release failure was not logged: {}",
        service_logs(&sb)
    );
    let logs = service_logs(&sb);
    assert!(logs.contains(&format!("of task {id}")), "{logs}");
    assert_eq!(
        pacer_admission::lease_count(&sb.pacer_home()).unwrap(),
        1,
        "the lease must stay: {logs}"
    );
    assert_eq!(starts(&log), 1, "{t}");
    drop(service);
    quiet(&sb);
}

#[test]
fn v8_a_stop_between_reserve_and_spawn_means_no_executor_ran() {
    let mut sb = setup(&[
        ("PACER_TEST_PAUSE_AT", "prepared"),
        ("PACER_TEST_PAUSE_MS", "120000"),
    ]);
    let log = claude(&sb, &long_turn(1500));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let marker = sb.pacer_home().join(".paused-prepared");
    assert!(sb.wait_until(WAIT, || marker.exists()), "never prepared");
    let reply = sb.http(&service, "task.stop", json!({"id": id}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    crash(&mut service);
    drop(service);
    sb.unset_env("PACER_TEST_PAUSE_AT");
    sb.unset_env("PACER_TEST_PAUSE_MS");
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "stopped", "{t}");
    assert!(
        t.to_string().contains("stopped before an executor ran"),
        "{t}"
    );
    assert_eq!(starts(&log), 0, "an agent ran: {t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

#[test]
fn v6_a_turn_with_no_output_for_the_window_is_marked_stalled() {
    let sb = setup(&[("PACER_TEST_NO_PROGRESS_S", "2")]);
    let _log = claude(&sb, &long_turn(40_000));
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    assert!(
        sb.wait_until(
            Duration::from_secs(8),
            || task(&sb, &service, &id)["progress"]["phase"] == "stalled"
        ),
        "never stalled: {}",
        task(&sb, &service, &id)
    );
    // The tracker's phase is on the record every surface reads, the list included.
    let list = sb.http(&service, "task.list", json!({})).json()["result"].clone();
    assert_eq!(list["tasks"][0]["progress"]["phase"], "stalled", "{list}");
    // FIX13: the attention rules raise a `stalled` item for it, in the snapshot every surface
    // reads, with the task's own actions.
    let snapshot =
        sb.http(&service, "snapshot.get", json!({})).json()["result"]["snapshot"].clone();
    let item = snapshot["attention"]
        .as_array()
        .and_then(|items| items.iter().find(|i| i["id"] == format!("stalled:{id}")))
        .unwrap_or_else(|| panic!("no stalled item: {}", snapshot["attention"]));
    assert_eq!(item["kind"], "stalled", "{item}");
    assert_eq!(item["taskId"], id.as_str(), "{item}");
    assert!(
        item["detail"]
            .as_str()
            .is_some_and(|d| d.starts_with("No progress for ")),
        "{item}"
    );
    assert_eq!(item["actions"][1]["op"], "task.stop", "{item}");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    drop(service);
    quiet(&sb);
}

#[test]
fn b2_a_stop_during_the_handshake_sends_no_turn_and_means_no_executor_ran() {
    stop_during_the_handshake("");
}

/// The same when the tracker could not confirm the end and supervision settles it.
#[test]
fn b2_a_stop_during_the_handshake_that_supervision_settles_means_no_executor_ran() {
    stop_during_the_handshake("unconfirmed");
}

fn stop_during_the_handshake(fault: &str) {
    let sb = setup(&[
        ("PACER_TEST_PAUSE_AT", "spawned"),
        ("PACER_TEST_PAUSE_MS", "4000"),
        ("PACER_TEST_TRACK_FAULT", fault),
    ]);
    let log = claude(&sb, &long_turn(30_000));
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let marker = sb.pacer_home().join(".paused-spawned");
    assert!(sb.wait_until(WAIT, || marker.exists()), "never spawned");
    let reply = sb.http(&service, "task.stop", json!({"id": id}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "stopped", "{t}");
    assert!(
        t.to_string().contains("stopped before an executor ran"),
        "{t}"
    );
    let dir = run_dir(&sb, &id);
    let journal = fs::read_to_string(dir.join("protocol.jsonl")).unwrap_or_default();
    assert!(
        !journal.contains("\"user\""),
        "a turn was sent after the stop"
    );
    if let Some(group) = child_pgid(&dir) {
        assert!(sb.group_processes(group).is_empty(), "agent still there");
    }
    assert_eq!(starts(&log), 1, "{t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// R2-B1: a service SIGKILLed while its tracker holds the task's record lock leaves the lock
/// file behind. The restarted service must take it over at once (the owner is dead), not wait
/// out the two-minute age rule.
#[test]
fn v1_a_crash_while_holding_the_task_lock_does_not_stall_the_restart() {
    let sb = setup(&[]);
    let log = claude(&sb, &long_turn(4000));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(dir.join("protocol.jsonl"))
            .is_ok_and(|j| j.contains("\"user\""))),
        "the turn was never sent"
    );
    crash(&mut service);
    drop(service);
    // What the dead tracker left: the lock file of its record, owned by a process that is gone.
    let mut gone = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let lock = sb.pacer_home().join("orca").join(format!("task-{id}.lock"));
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, format!("{pid}\tThu Jan  1 00:00:00 1970\n")).unwrap();
    let began = std::time::Instant::now();
    let service = sb.serve();
    let done = |t: &Value| t["state"] == "done";
    assert!(
        sb.wait_until(Duration::from_secs(40), || done(&task(&sb, &service, &id))),
        "the restart stalled on the dead holder's lock: {}\n{}",
        task(&sb, &service, &id),
        service_logs(&sb)
    );
    assert!(began.elapsed() < Duration::from_secs(40));
    assert_eq!(starts(&log), 1);
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// X3: the wrapper is killed after it spawned `_attempt-exec` and before it
/// released the gate, while the service that launched it is alive. `_attempt-exec` leaves
/// without running the agent, the attempt is launched again, and exactly one agent ever ran.
/// (A service that dies in the same window is X2 above: the wrapper never depends on it, and
/// the seam cannot hold the wrapper before `pid`.)
#[test]
fn x3_a_wrapper_killed_at_the_gate_means_no_agent_ran_and_the_attempt_relaunches() {
    let sb = setup(&[("PACER_TEST_BEFORE_GATE_MS", "20000")]);
    let log = claude(&sb, &long_turn(1500));
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || dir.join("child").exists()),
        "the agent never reached the gate: {}",
        service_logs(&sb)
    );
    let wrapper = pid_of(&dir, "pid").expect("the wrapper's pid");
    let pgid = child_pgid(&dir).expect("the agent's group");
    sigkill(wrapper);
    assert!(
        sb.wait_until(Duration::from_secs(20), || group_left(pgid).is_empty()),
        "_attempt-exec stayed: {:?}",
        group_left(pgid)
    );
    assert_eq!(starts(&log), 0, "the agent ran without the gate opening");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(starts(&log), 1, "exactly one agent may have run: {t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// X3 with the service gone too: the service dies and the wrapper is killed while the agent
/// waits at the gate. The next service finds no wrapper, no receipt and the gate's marker, so
/// no agent ran: it launches the attempt again, and exactly one agent ever ran.
#[test]
fn x3_a_service_and_wrapper_lost_at_the_gate_relaunch_with_one_agent() {
    let mut sb = setup(&[("PACER_TEST_BEFORE_GATE_MS", "20000")]);
    let log = claude(&sb, &long_turn(1500));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || dir.join("child").exists()),
        "the agent never reached the gate: {}",
        service_logs(&sb)
    );
    let wrapper = pid_of(&dir, "pid").expect("the wrapper's pid");
    let pgid = child_pgid(&dir).expect("the agent's group");
    crash(&mut service);
    drop(service);
    sigkill(wrapper);
    assert!(
        sb.wait_until(Duration::from_secs(20), || group_left(pgid).is_empty()),
        "_attempt-exec stayed: {:?}",
        group_left(pgid)
    );
    assert_eq!(starts(&log), 0, "the agent ran without the gate opening");
    sb.unset_env("PACER_TEST_BEFORE_GATE_MS");
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(starts(&log), 1, "exactly one agent may have run: {t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// X6, torn tail: a crash in the middle of a journal write leaves a partial last line. The next
/// service folds the journal without it, counts it, and settles the task `done`.
#[test]
fn x6_a_torn_journal_tail_is_skipped_and_counted_and_the_task_settles_done() {
    let sb = setup(&[]);
    let log = claude(&sb, &long_turn(1500));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(dir.join("protocol.jsonl"))
            .is_ok_and(|j| j.contains("\"user\""))),
        "the turn was never sent"
    );
    crash(&mut service);
    drop(service);
    // The wrapper outlives the service and finishes the turn; it then waits for its input to
    // close. The tail is torn as if the process had died halfway through one more line.
    let journal = dir.join("protocol.jsonl");
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(&journal)
            .is_ok_and(|j| j.contains("\"result\""))),
        "the turn never ended"
    );
    let clean = pacer_exec::journal::read_from(&dir, 0).unwrap();
    assert_eq!(clean.torn, 0);
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&journal).unwrap();
        f.write_all(br#"{"seq":99999,"dir":"out","at":1,"msg":{"type":"ass"#)
            .unwrap();
    }
    let torn = pacer_exec::journal::read_from(&dir, 0).unwrap();
    assert_eq!(torn.torn, 1, "journal_torn");
    assert_eq!(torn.lines.len(), clean.lines.len());
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert!(t.to_string().contains("all done"), "{t}");
    assert!(
        pacer_exec::journal::read_from(&dir, 0).unwrap().torn >= 1,
        "the damaged line was repaired away"
    );
    assert_eq!(starts(&log), 1, "{t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// X6, the cap: a journal that would pass its cap fails the attempt `protocol_journal_full`,
/// with the cap in the task's report, and the agent's group is gone.
#[test]
fn x6_a_journal_past_the_cap_fails_the_task_with_the_cap_in_task_get() {
    let sb = setup(&[("PACER_TEST_JOURNAL_CAP", "4096")]);
    let chatty: Vec<Act> = (0..60)
        .map(|n| Act::text(&format!("line {n} {}", "x".repeat(200))))
        .chain([Act::ok("all done")])
        .collect();
    let _log = claude(
        &sb,
        &Scenario {
            turns: vec![chatty],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "failed", "{t}");
    let shown = t.to_string();
    assert!(shown.contains("protocol_journal_full"), "{shown}");
    assert!(
        shown.contains("protocol journal full (4096 bytes)"),
        "{shown}"
    );
    assert!(
        fs::metadata(dir.join("protocol.jsonl")).unwrap().len() <= 4096,
        "the journal grew past its cap"
    );
    if let Some(pgid) = child_pgid(&dir) {
        assert_group_gone(&sb, pgid, "agent");
    }
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// E3: `timeout_min` 1 with a turn that would run two minutes. The tracker sends the interrupt
/// first, and it is journaled; the task settles failed as timed out, and the agent's group is gone.
#[test]
fn e3_the_timeout_interrupts_first_then_settles_with_the_agent_group_gone() {
    let sb = setup(&[]);
    let log = claude(&sb, &long_turn(120_000));
    let service = sb.serve();
    let reply = sb.http(
        &service,
        "task.delegate",
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true, "timeout_min": 1}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || child_pgid(&dir).is_some()),
        "the agent never started"
    );
    let pgid = child_pgid(&dir).unwrap();
    let wrapper = pid_of(&dir, "pid").unwrap();
    let started = std::time::Instant::now();
    let t = settled(&sb, &service, &id);
    assert!(
        started.elapsed() >= Duration::from_secs(45),
        "settled before the timeout: {t}"
    );
    assert_eq!(t["state"], "failed", "{t}");
    assert!(t.to_string().contains("timed out after 1 min"), "{t}");
    assert_eq!(t["attempts"][0]["timedOut"], true, "{t}");
    let journal = fs::read_to_string(dir.join("protocol.jsonl")).unwrap_or_default();
    assert!(journal.contains("interrupt"), "no interrupt was journaled");
    assert_group_gone(&sb, wrapper, "wrapper");
    assert_group_gone(&sb, pgid, "agent");
    use nix::unistd::Pid;
    assert!(
        nix::sys::signal::killpg(Pid::from_raw(pgid as i32), None).is_err(),
        "kill -0 -{pgid} still succeeds"
    );
    assert_eq!(starts(&log), 1, "{t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// E3, the verdict survives the tracker: the service dies right after the interrupt is
/// journaled; the wrapper ends the agent, and the next service settles from the receipt. It
/// still says the task timed out, not just that the agent exited 0.
#[test]
fn e3_a_timeout_acted_on_is_still_a_timeout_when_recovery_settles_it() {
    let sb = setup(&[]);
    let log = claude(&sb, &long_turn(120_000));
    let mut service = sb.serve();
    let reply = sb.http(
        &service,
        "task.delegate",
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true, "timeout_min": 1}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(Duration::from_secs(240), || dir.join("timed-out").exists()),
        "the tracker never acted on the timeout: {}",
        service_logs(&sb)
    );
    crash(&mut service);
    drop(service);
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "failed", "{t}");
    assert_eq!(t["attempts"][0]["timedOut"], true, "{t}");
    assert!(t.to_string().contains("timed out after 1 min"), "{t}");
    assert_eq!(starts(&log), 1, "{t}");
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}
