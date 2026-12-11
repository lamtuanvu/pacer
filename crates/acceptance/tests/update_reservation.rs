#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S4.10 scenarios: the update reservation in `desktop-updates/admission.sqlite`, the native
//! `service.work` and `service.handover`, with the core off. The reservation is taken the way
//! a desktop update transaction takes it (`pacer_admission::reserve` on the sandbox home), or
//! comes from a database the TypeScript service wrote. Stub agents are first on `PATH`;
//! `launchctl` and `systemctl` are recording stubs; `HOME` and `PACER_HOME` are temporary.
//! Only processes this test started (the service, and the wrappers and agents it starts) are
//! signalled.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);
const MAINTENANCE: &str = "Desktop update maintenance is reserved";

fn setup() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_LOGIN_ENV", "off");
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

fn starts(file: &Path) -> usize {
    fs::read_to_string(file).map_or(0, |t| t.lines().count())
}

fn turn(sleep_ms: u64) -> Scenario {
    Scenario {
        turns: vec![vec![
            Act::Sleep(sleep_ms),
            Act::text("all done"),
            Act::ok("all done"),
        ]],
        ..Scenario::default()
    }
}

fn ok(reply: &pacer_acceptance::HttpReply) -> Value {
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"].clone()
}

fn delegate(sb: &Sandbox, service: &Service, goal: &str) -> String {
    let reply = sb.http(
        service,
        "task.delegate",
        json!({"goal": goal, "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    ok(&reply)["task_id"].as_str().unwrap().to_owned()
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

fn turn_sent(dir: &Path) -> bool {
    fs::read_to_string(dir.join("protocol.jsonl")).is_ok_and(|j| j.contains("\"user\""))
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

fn no_lease(sb: &Sandbox) {
    assert!(
        sb.wait_until(WAIT, || pacer_admission::lease_count(&sb.pacer_home())
            .unwrap()
            == 0),
        "a lease outlived the task"
    );
}

/// A queued task stays queued, with no run directory and no agent start, for several drain
/// ticks.
fn stays_queued(sb: &Sandbox, service: &Service, id: &str, log: &Path) {
    std::thread::sleep(Duration::from_secs(6));
    let t = task(sb, service, id);
    assert_eq!(t["state"], "queued", "{t}");
    assert!(t["run"].is_null(), "{t}");
    assert!(!sb.pacer_home().join("runs").join(id).exists(), "{t}");
    assert_eq!(starts(log), 0, "an agent started under the reservation");
}

/// Installs a TypeScript-written admission database (`crates/admission/tests/fixtures`).
fn install_ts_fixture(sb: &Sandbox, name: &str) {
    let dir = sb.pacer_home().join("desktop-updates");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../admission/tests/fixtures")
        .join(name);
    let db = dir.join("admission.sqlite");
    fs::copy(source, &db).unwrap();
    fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
}

/// Given a reservation held by a transaction, a task launch and a terminal launch are refused
/// with the update reason and no process starts; after the release the task runs.
#[test]
fn a_reservation_refuses_task_and_terminal_launches_until_released() {
    let sb = setup();
    let log = claude(&sb, &turn(0));
    let reserved = pacer_admission::reserve(&sb.pacer_home(), "tx-acceptance", &[]).unwrap();
    assert!(reserved.reserved, "{reserved:?}");
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    stays_queued(&sb, &service, &id, &log);
    // A terminal (session) launch: refused before its host or shell starts.
    let reply = sb.http(
        &service,
        "terminal.create",
        json!({"kind": "shell", "request_id": "req-1"}),
    );
    let body = reply.json();
    assert_ne!(reply.status, 200, "{}", reply.body);
    assert!(
        reply.body.contains(MAINTENANCE),
        "the refusal does not name the update: {}",
        reply.body
    );
    let terminals = sb.pacer_home().join("terminals");
    for entry in fs::read_dir(&terminals).into_iter().flatten().flatten() {
        assert!(
            !entry.path().join("pid").exists(),
            "a terminal host started: {body}"
        );
    }
    // service.handover defers while the reservation refuses new work.
    let handover = ok(&sb.http(&service, "service.handover", json!({"wait_s": 0})));
    assert_eq!(handover["deferred"], true, "{handover}");
    assert_eq!(handover["handed_over"], 0, "{handover}");
    // The transaction releases; the queued task launches and runs.
    pacer_admission::release(&sb.pacer_home(), "tx-acceptance").unwrap();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(starts(&log), 1);
    no_lease(&sb);
    drop(service);
    quiet(&sb);
}

/// Given a launch that began before the reservation, the reservation waits for its lease to
/// finish; the service's death does not release it while the attempt's wrapper lives.
#[test]
fn a_launch_that_began_first_holds_the_reservation_off_across_a_crash() {
    let sb = setup();
    let log = claude(&sb, &turn(8000));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || turn_sent(&dir)),
        "the turn was never sent"
    );
    let refused = pacer_admission::reserve(&sb.pacer_home(), "tx-wait", &[]).unwrap();
    assert!(!refused.reserved);
    assert!(refused.blockers.iter().any(|b| b.id == id), "{refused:?}");
    // The holder (this service) dies by SIGKILL; its wrapper and agent keep running.
    crash(&mut service);
    drop(service);
    let still = pacer_admission::reserve(&sb.pacer_home(), "tx-wait", &[]).unwrap();
    assert!(
        !still.reserved,
        "a crashed holder's live attempt stopped blocking"
    );
    // A new service re-attaches; once the attempt settles, the reservation is granted.
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    no_lease(&sb);
    assert!(
        sb.wait_until(WAIT, || pacer_admission::reserve(
            &sb.pacer_home(),
            "tx-wait",
            &[]
        )
        .unwrap()
        .reserved),
        "the reservation was never granted"
    );
    assert_eq!(starts(&log), 1);
    pacer_admission::release(&sb.pacer_home(), "tx-wait").unwrap();
    drop(service);
    quiet(&sb);
}

/// Given a crashed holder (the service, kill -9, and then its attempt's wrapper and agent),
/// the stale lease is reclaimed by process identity and the file stays in the shape the
/// desktop helper accepts (mode 0600, one link).
#[test]
fn a_crashed_holder_is_reclaimed_and_the_file_stays_private() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let sb = setup();
    let _log = claude(&sb, &turn(60_000));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || turn_sent(&dir)),
        "the turn was never sent"
    );
    crash(&mut service);
    drop(service);
    // What the dead service started: its wrapper and the agent's process group.
    let wrapper: i32 = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let child: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("child")).unwrap()).unwrap();
    let group = child["pgid"].as_i64().unwrap() as i32;
    let _ = kill(Pid::from_raw(wrapper), Signal::SIGKILL);
    let _ = kill(Pid::from_raw(-group), Signal::SIGKILL);
    assert!(
        sb.wait_until(Duration::from_secs(15), || sb
            .group_processes(group as u32)
            .is_empty()
            && sb.group_processes(wrapper as u32).is_empty()),
        "the attempt did not die"
    );
    // Nothing of the attempt lives, so its lease is reclaimed by process identity, but the
    // run has no exit receipt and the task record still says running: the stored run blocks
    // (TypeScript's storedBlockers, D2) until a service settles it and writes the receipt.
    let refused = pacer_admission::reserve(&sb.pacer_home(), "tx-crash", &[]).unwrap();
    assert!(!refused.reserved, "{refused:?}");
    assert_eq!(pacer_admission::lease_count(&sb.pacer_home()).unwrap(), 0);
    // The crash came before any outcome was committed, so there is no receipt: the next
    // service plans the attempt as lost (not finished with 137) and closes the receipt only
    // after the settle is written.
    assert!(!dir.join("exit").exists());
    let service = sb.serve();
    let settled = settled(&sb, &service, &id);
    assert!(
        settled.to_string().contains("the executor was lost"),
        "recovery did not plan the attempt as lost: {settled}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("exit")).unwrap(),
        "137",
        "{settled}"
    );
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".exit."))
        .collect();
    assert!(leftovers.is_empty(), "the receipt's temporary file stayed");
    let granted = pacer_admission::reserve(&sb.pacer_home(), "tx-crash", &[]).unwrap();
    assert!(granted.reserved, "{granted:?}");
    assert_eq!(pacer_admission::lease_count(&sb.pacer_home()).unwrap(), 0);
    let db = sb.pacer_home().join("desktop-updates/admission.sqlite");
    let meta = fs::metadata(&db).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_eq!(meta.mode() & 0o7777, 0o600);
    assert_eq!(meta.nlink(), 1);
    let parent = fs::metadata(db.parent().unwrap()).unwrap();
    assert_eq!(parent.mode() & 0o7777, 0o700);
    pacer_admission::release(&sb.pacer_home(), "tx-crash").unwrap();
    drop(service);
    quiet(&sb);
}

/// Given running wrappers and a service restart, `service.work` lists them with versions (no
/// paths) and `service.handover` returns zero moved without error, over HTTP and stdio.
#[test]
fn after_a_restart_service_work_lists_the_running_attempt_and_handover_moves_nothing() {
    let sb = setup();
    let log = claude(&sb, &turn(10_000));
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let dir = run_dir(&sb, &id);
    assert!(
        sb.wait_until(WAIT, || turn_sent(&dir)),
        "the turn was never sent"
    );
    crash(&mut service);
    drop(service);
    let service = sb.serve();
    let work = ok(&sb.http(&service, "service.work", json!({})));
    let version = work["pacer"].as_str().unwrap().to_owned();
    assert!(!version.is_empty(), "{work}");
    assert_eq!(
        work["tasks"],
        json!([{"task_id": id, "runner_pacer": version, "older": false}]),
        "{work}"
    );
    assert_eq!(work["counts"]["tasks"], 1, "{work}");
    assert_eq!(work["counts"]["older_runners"], 0, "{work}");
    let home = sb.pacer_home().display().to_string();
    assert!(!work.to_string().contains(&home), "paths leaked: {work}");
    let handover = ok(&sb.http(&service, "service.handover", json!({"wait_s": 60})));
    assert_eq!(handover["handed_over"], 0, "{handover}");
    assert_eq!(handover["kept_on_previous_runner"], 0, "{handover}");
    assert_eq!(handover["tasks"], 1, "{handover}");
    assert!(handover.get("deferred").is_none(), "{handover}");
    assert_eq!(
        handover["summary"],
        format!(
            "Updated to v{version}. 1 task and 0 sessions kept running; 0 stayed on the previous runner."
        )
    );
    // The same answers over stdio.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("service.work", json!({}));
    assert_eq!(reply["result"]["counts"]["tasks"], 1, "{reply}");
    let reply = rpc.call("service.handover", json!({}));
    assert_eq!(reply["result"]["handed_over"], 0, "{reply}");
    drop(rpc);
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(starts(&log), 1, "{t}");
    drop(service);
    quiet(&sb);
}

/// A TypeScript-era runner (a `pacer _run` process, `runnerPid` on the record) is reported to
/// finish on its old code and counted as kept on the previous runner.
#[test]
fn a_typescript_era_runner_finishes_on_old_code() {
    let sb = setup();
    let id = "t-20261211-000000-0007";
    let run = sb.pacer_home().join("runs").join(id).join("1");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("run.sh"), "").unwrap();
    let record = json!({"id": id, "rev": 2, "state": "running", "createdAt": 1.0,
        "brief": {"goal": "an old task", "repo": sb.repo().display().to_string()},
        "attempts": [], "executor": "claude-code", "runnerPacer": "0.17.0",
        "run": {"dir": run.display().to_string(), "attempt": 1}});
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(&record, 1.0)
        .unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let work = rpc.call("service.work", json!({}));
    let row = &work["result"]["tasks"][0];
    assert_eq!(row["task_id"], id, "{work}");
    assert_eq!(row["runner_pacer"], "0.17.0", "{work}");
    assert_eq!(row["older"], true, "{work}");
    assert_eq!(row["finish_on_old_code"], true, "{work}");
    let handover = rpc.call("service.handover", json!({}));
    assert_eq!(handover["result"]["handed_over"], 0, "{handover}");
    assert_eq!(
        handover["result"]["kept_on_previous_runner"], 1,
        "{handover}"
    );
    drop(rpc);
    quiet(&sb);
}

/// Given an `admission.sqlite` the TypeScript service wrote with a reservation held, the Rust
/// service reads it: launches wait, handover defers; once the transaction releases, work runs.
#[test]
fn a_typescript_written_reservation_is_honoured() {
    let sb = setup();
    let log = claude(&sb, &turn(0));
    install_ts_fixture(&sb, "ts-reserved.sqlite");
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    stays_queued(&sb, &service, &id, &log);
    let handover = ok(&sb.http(&service, "service.handover", json!({})));
    assert_eq!(handover["deferred"], true, "{handover}");
    pacer_admission::release(&sb.pacer_home(), "ts-transaction-1").unwrap();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    drop(service);
    quiet(&sb);
}
