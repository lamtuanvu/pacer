#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.15.9c: tasks of the TypeScript runner found at cutover (X4, X5, F2; the black-box tests of
//! `pacer-runner`'s `supervise/legacy.rs`). A home written by the last TypeScript release holds a
//! `running` task whose run directory has no `launch.json`: a `run.sh` or `_session <dir>`
//! wrapper, an `exit` receipt, perhaps a `report.json`, and a runner pid. The fixtures here are
//! plain shell processes whose command lines have the TypeScript shapes, plus a task record
//! edited into that state. The service must not drive or kill what is alive, must not adopt a
//! task whose runner is alive, and must settle the rest from the receipts. Stub agents only: no
//! agent is ever started (the `starts` log stays empty), `HOME` and `PACER_HOME` are temporary.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::{fs, path::Path, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn setup() -> (Sandbox, PathBuf) {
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
    // A claude stub that records every protocol start: a legacy task must never start one.
    let file = sb.scratch("claude-scenario").join("scenario.json");
    let scenario = Scenario {
        turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
        ..Scenario::default()
    };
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
    (sb, starts)
}

fn starts(file: &Path) -> usize {
    fs::read_to_string(file).map_or(0, |t| t.lines().count())
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// A queued task, delegated over stdio with no service running (nothing drains it).
fn queued(sb: &Sandbox) -> String {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call(
        "task.delegate",
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    assert!(reply["error"].is_null(), "{reply}");
    let id = reply["result"]["task_id"].as_str().unwrap().to_owned();
    assert_eq!(rpc.finish(), Some(0));
    id
}

/// Edits the stored record, with no service holding it.
fn edit(sb: &Sandbox, id: &str, f: impl FnOnce(&mut Value)) {
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .update_current(id, now(), |t| {
            f(t);
            Ok(())
        })
        .unwrap();
}

fn read(sb: &Sandbox, id: &str) -> Value {
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store.read(id).unwrap().unwrap()
}

/// The processes a scenario started; each is killed by pid when the test ends.
#[derive(Default)]
struct Fixtures(Vec<Child>);

impl Fixtures {
    fn spawn(&mut self, mut command: Command) -> u32 {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        self.0.push(child);
        pid
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn alive(pid: u32) -> bool {
    use nix::{sys::signal::kill, unistd::Pid};
    kill(Pid::from_raw(pid as i32), None).is_ok()
        && std::process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|o| {
                let stat = String::from_utf8_lossy(&o.stdout);
                !stat.trim().is_empty() && !stat.trim().starts_with('Z')
            })
}

/// The TypeScript `run.sh` wrapper: waits for `finish`, then leaves its receipts as the
/// TypeScript runner's wrapper did (`report.json` when given, then `exit`).
fn run_sh(dir: &Path, report: Option<&str>, exit: i32) {
    fs::create_dir_all(dir).unwrap();
    let write_report = report.map_or(String::new(), |r| {
        format!("printf '%s' '{r}' > \"$d/report.json\"\n")
    });
    fs::write(
        dir.join("run.sh"),
        format!(
            "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nwhile [ ! -e \"$d/finish\" ]; do sleep 0.2; done\n{write_report}echo {exit} > \"$d/exit\"\n"
        ),
    )
    .unwrap();
}

fn start_run_sh(fx: &mut Fixtures, dir: &Path) -> u32 {
    let mut command = Command::new("/bin/sh");
    command.arg(dir.join("run.sh"));
    let pid = fx.spawn(command);
    fs::write(dir.join("pid"), pid.to_string()).unwrap();
    pid
}

/// The interactive wrapper shape: `... _session <dir>` (the TypeScript `_session` mode).
fn start_session(fx: &mut Fixtures, dir: &Path, report: Option<&str>, exit: Option<i32>) -> u32 {
    fs::create_dir_all(dir).unwrap();
    let write_report = report.map_or(String::new(), |r| {
        format!("printf '%s' '{r}' > \"$1/report.json\"; ")
    });
    let write_exit = exit.map_or(String::new(), |c| format!("echo {c} > \"$1/exit\"; "));
    let script =
        format!("while [ ! -e \"$1/finish\" ]; do sleep 0.2; done; {write_report}{write_exit}:");
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        // `$0` of the script is the word before the directory, so the command line ends with
        // `_session <dir>`, as `pacer _session <dir>` did.
        .arg("_session")
        .arg(dir);
    let pid = fx.spawn(command);
    fs::write(dir.join("pid"), pid.to_string()).unwrap();
    pid
}

/// Turns the queued task into a `running` task of the TypeScript runner.
fn as_typescript_running(sb: &Sandbox, id: &str, dir: &Path, runner: Option<u32>, state: &str) {
    edit(sb, id, |t| {
        let at = now();
        t["state"] = json!(state);
        t["executor"] = json!("claude-code");
        t["run"] = json!({"dir": dir.display().to_string(), "attempt": 1, "startedAt": at,
            "executor": "claude-code", "backend": "direct"});
        t["attemptStartedAt"] = json!(at);
        if let Some(pid) = runner {
            t["runnerPid"] = json!(pid);
        }
        if state == "stopped" {
            t["handover"] = json!({"state": "handed-over", "at": at});
        }
        if let Some(m) = t.as_object_mut() {
            m.remove("queue");
        }
    });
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

/// Nothing of the native wrapper appeared in the directory: it was neither driven nor started
/// again.
fn assert_not_driven(dir: &Path) {
    for native in ["launch.json", "protocol.jsonl", "child", "started"] {
        assert!(!dir.join(native).exists(), "{native} appeared in {dir:?}");
    }
}

/// Let the supervise loop run a few ticks.
fn ticks(sb: &Sandbox) {
    sb.wait_until(Duration::from_secs(6), || false);
}

/// X4: a TypeScript runner that is alive finishes its own task. Nothing is adopted, driven or
/// settled while it lives, even with the wrapper's receipt on disk; once it has gone the receipts
/// settle the task, once.
#[test]
fn x4_a_live_typescript_runner_is_not_adopted_until_it_exits() {
    let (sb, log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    run_sh(
        &dir,
        Some(r#"{"status":"done","summary":"written by ts"}"#),
        0,
    );
    let mut fx = Fixtures::default();
    let wrapper = start_run_sh(&mut fx, &dir);
    let mut sleeper = Command::new("/bin/sleep");
    sleeper.arg("600");
    let runner = fx.spawn(sleeper);
    as_typescript_running(&sb, &id, &dir, Some(runner), "running");
    let service = sb.serve();
    ticks(&sb);
    let t = task(&sb, &service, &id);
    assert_eq!(t["state"], "running", "{t}");
    assert!(alive(wrapper), "the live wrapper was killed");
    assert!(alive(runner), "the live runner was killed");
    assert_not_driven(&dir);
    // The wrapper finishes by itself and leaves its receipts; the runner still lives.
    fs::write(dir.join("finish"), "").unwrap();
    assert!(
        sb.wait_until(WAIT, || dir.join("exit").exists()),
        "the fixture wrapper never finished"
    );
    ticks(&sb);
    let t = task(&sb, &service, &id);
    assert_eq!(t["state"], "running", "adopted under a live runner: {t}");
    assert!(
        read(&sb, &id)["attempts"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    // The runner exits: one finisher settles it from the receipts.
    {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        kill(Pid::from_raw(runner as i32), Signal::SIGKILL).unwrap();
    }
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert!(t.to_string().contains("written by ts"), "{t}");
    let record = read(&sb, &id);
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1, "{record}");
    assert_eq!(record["attempts"][0]["exitCode"], 0, "{record}");
    assert!(record["run"].is_null() && record["runnerPid"].is_null());
    assert_eq!(
        starts(&log),
        0,
        "an agent was started for a TypeScript task"
    );
    drop(service);
    quiet(&sb);
}

/// The legacy settle, one row at a time: what the receipts say is the outcome.
#[test]
fn a_dead_typescript_wrapper_settles_from_its_exit_and_report() {
    let rows: [(Option<&str>, Option<i32>, &str, &str); 4] = [
        (
            Some(r#"{"status":"done","summary":"all written"}"#),
            Some(0),
            "done",
            "all written",
        ),
        (
            Some(r#"{"status":"failed","report":"tests broke"}"#),
            Some(1),
            "failed",
            "tests broke",
        ),
        (
            None,
            Some(0),
            "partial",
            "finished under the previous version",
        ),
        (
            None,
            None,
            "failed",
            "the attempt of the previous version ended without a recorded exit",
        ),
    ];
    for (report, exit, state, text) in rows {
        let (sb, log) = setup();
        let id = queued(&sb);
        let dir = sb.pacer_home().join("runs").join(&id).join("1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
        if let Some(r) = report {
            fs::write(dir.join("report.json"), r).unwrap();
        }
        if let Some(code) = exit {
            fs::write(dir.join("exit"), format!("{code}\n")).unwrap();
        }
        as_typescript_running(&sb, &id, &dir, None, "running");
        let service = sb.serve();
        let t = settled(&sb, &service, &id);
        assert_eq!(t["state"], state, "{report:?} {exit:?}: {t}");
        assert!(t.to_string().contains(text), "{text}: {t}");
        let record = read(&sb, &id);
        assert_eq!(record["attempts"].as_array().unwrap().len(), 1, "{record}");
        assert_eq!(
            record["attempts"][0]["exitCode"],
            exit.unwrap_or(137),
            "{record}"
        );
        assert_eq!(record["result"]["status"], state, "{record}");
        assert_not_driven(&dir);
        assert_eq!(starts(&log), 0);
        drop(service);
        quiet(&sb);
    }
}

/// A stop request on the record wins over whatever the wrapper reported.
#[test]
fn a_typescript_task_with_a_stop_pending_settles_stopped() {
    let (sb, _log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::write(dir.join("exit"), "143\n").unwrap();
    as_typescript_running(&sb, &id, &dir, None, "running");
    edit(&sb, &id, |t| {
        t["stopPending"] = json!({"requestedAt": now(), "by": "user"});
    });
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "stopped", "{t}");
    assert!(
        t.to_string()
            .contains("Executor exited after stop was requested"),
        "{t}"
    );
    drop(service);
    quiet(&sb);
}

/// X5: a task handed over from the TypeScript runner as `stopped` while its `run.sh` still runs
/// is taken up again as `running` (reattach), left alone while the wrapper lives, and finished
/// from its receipts.
#[test]
fn x5_a_handed_over_stopped_task_with_a_live_wrapper_reattaches_then_finishes() {
    let (sb, log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    run_sh(
        &dir,
        Some(r#"{"status":"done","summary":"handed over and done"}"#),
        0,
    );
    let mut fx = Fixtures::default();
    let wrapper = start_run_sh(&mut fx, &dir);
    as_typescript_running(&sb, &id, &dir, None, "stopped");
    let service = sb.serve();
    assert!(
        sb.wait_until(WAIT, || task(&sb, &service, &id)["state"] == "running"),
        "never reattached: {}",
        task(&sb, &service, &id)
    );
    ticks(&sb);
    assert_eq!(task(&sb, &service, &id)["state"], "running");
    assert!(alive(wrapper), "the handed-over wrapper was killed");
    assert_not_driven(&dir);
    fs::write(dir.join("finish"), "").unwrap();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert!(t.to_string().contains("handed over and done"), "{t}");
    assert_eq!(starts(&log), 0);
    drop(service);
    quiet(&sb);
}

/// A stopped task that is not a TypeScript handover (no live wrapper, no marker) stays stopped.
#[test]
fn a_stopped_task_without_a_handover_marker_is_left_alone() {
    let (sb, _log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    run_sh(&dir, None, 0);
    let mut fx = Fixtures::default();
    let wrapper = start_run_sh(&mut fx, &dir);
    as_typescript_running(&sb, &id, &dir, None, "stopped");
    edit(&sb, &id, |t| {
        t.as_object_mut().unwrap().remove("handover");
    });
    let service = sb.serve();
    ticks(&sb);
    assert_eq!(task(&sb, &service, &id)["state"], "stopped");
    assert!(alive(wrapper));
    drop(service);
    quiet(&sb);
}

/// F2: an interactive TypeScript attempt (`_session <dir>`) live at cutover is not driven and
/// not killed; when it exits the task settles from its receipt and the TypeScript report file.
#[test]
fn f2_a_live_typescript_session_is_left_alone_then_settles_from_its_report() {
    let (sb, log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    let mut fx = Fixtures::default();
    let wrapper = start_session(
        &mut fx,
        &dir,
        Some(r#"{"status":"done","text":"interactive work done"}"#),
        Some(0),
    );
    as_typescript_running(&sb, &id, &dir, None, "running");
    let service = sb.serve();
    ticks(&sb);
    let t = task(&sb, &service, &id);
    assert_eq!(t["state"], "running", "{t}");
    assert!(alive(wrapper), "the live session wrapper was killed");
    assert_not_driven(&dir);
    fs::write(dir.join("finish"), "").unwrap();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert!(t.to_string().contains("interactive work done"), "{t}");
    assert_eq!(starts(&log), 0);
    drop(service);
    quiet(&sb);
}

/// F2 without a report file: the exit receipt alone makes the outcome `partial`.
#[test]
fn f2_a_session_that_leaves_no_report_settles_partial_under_the_previous_version() {
    let (sb, _log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    let mut fx = Fixtures::default();
    let wrapper = start_session(&mut fx, &dir, None, Some(0));
    as_typescript_running(&sb, &id, &dir, None, "running");
    let service = sb.serve();
    ticks(&sb);
    assert_eq!(task(&sb, &service, &id)["state"], "running");
    assert!(alive(wrapper));
    fs::write(dir.join("finish"), "").unwrap();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "partial", "{t}");
    assert!(
        t.to_string()
            .contains("finished under the previous version"),
        "{t}"
    );
    assert_not_driven(&dir);
    drop(service);
    quiet(&sb);
}

/// A runner pid that is dead (or reused by a process born after the attempt) does not hold the
/// task: it is recovered like any other.
#[test]
fn a_dead_runner_pid_does_not_hold_a_typescript_task() {
    let (sb, _log) = setup();
    let id = queued(&sb);
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::write(dir.join("exit"), "0\n").unwrap();
    fs::write(
        dir.join("report.json"),
        r#"{"status":"done","summary":"ok"}"#,
    )
    .unwrap();
    // A pid that has certainly ended: a child collected before the service starts.
    let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    as_typescript_running(&sb, &id, &dir, Some(pid), "running");
    let service = sb.serve();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    drop(service);
    quiet(&sb);
}
