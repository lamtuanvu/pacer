#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S5.9 uses the native runner, protocol stubs and the real PTY host, with Core off.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const WAIT: Duration = Duration::from_secs(45);
const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    for name in [
        "codex",
        "opencode",
        "grok",
        "cursor-agent",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(name, "#!/bin/sh\nexit 97\n");
    }
    let scenario = sb.scratch("scenario").join("claude.json");
    fs::write(
        &scenario,
        Scenario {
            turns: vec![vec![Act::WaitInterrupt]],
            ..Default::default()
        }
        .to_json()
        .to_string(),
    )
    .unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            r#"#!/bin/sh
case "$*" in
 *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' "$@" ;;
 --resume*) printf '%s\n' "$@" > "$PACER_RUN_DIR/resume.argv"
 /bin/pwd > "$PACER_RUN_DIR/resume.cwd"
 /usr/bin/env > "$PACER_RUN_DIR/resume.env"
 while :; do /bin/sleep 0.05; done ;;
 *) exec "$(dirname "$0")/claude-probe" "$@" ;;
esac
"#,
            scenario.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    sb
}
fn task(sb: &Sandbox, id: &str) -> Value {
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap()
}
fn result(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn delegate(sb: &Sandbox, s: &Service) -> String {
    let created = result(
        sb,
        s,
        "task.delegate",
        json!({"goal":"wait for takeover", "repo":sb.repo(), "difficulty":"simple","force":true}),
    );
    let id = created["task_id"].as_str().unwrap().to_string();
    assert!(
        sb.wait_until(WAIT, || task(sb, &id)["harnessSession"].is_string()),
        "{}",
        task(sb, &id)
    );
    id
}
/// Stop all PTY hosts this scenario could have created, including on an assertion failure.
struct Hosts(PathBuf);
impl Drop for Hosts {
    fn drop(&mut self) {
        fn visit(dir: &std::path::Path) {
            if dir.join("host.stop.token").is_file() {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let _ = rt.block_on(pacer_session_host::run_dir::stop_run(dir, 0));
                return;
            }
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    visit(&entry.path());
                }
            }
        }
        visit(&self.0);
    }
}
#[test]
fn running_claude_stops_then_resumes_in_an_owned_pty() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let before = task(&sb, &id);
    let old_dir = PathBuf::from(before["run"]["dir"].as_str().unwrap());
    let taken = result(&sb, &s, "task.takeover", json!({"id":id}));
    assert_eq!(taken["state"], "driving");
    let current = task(&sb, &id);
    let dir = PathBuf::from(current["run"]["dir"].as_str().unwrap());
    assert!(old_dir.join("exit").exists());
    assert!(sb.wait_until(WAIT, || dir.join("resume.argv").exists()));
    assert_eq!(
        fs::read_to_string(dir.join("resume.argv")).unwrap(),
        format!("--resume\n{}\n", before["harnessSession"].as_str().unwrap())
    );
    assert_eq!(
        fs::read_to_string(dir.join("resume.cwd")).unwrap().trim(),
        before["worktree"].as_str().unwrap()
    );
    let env = fs::read_to_string(dir.join("resume.env")).unwrap();
    assert!(env.contains("PACER_ROLE=executor\n"));
    for key in [
        "PACER_RUN_GRANT=",
        "PACER_WORK_GRANT=",
        "PACER_AUTH_TOKEN=",
        "PACER_HOST_SOCKET=",
        "PACER_ENFORCEMENT_TOKEN=",
    ] {
        assert!(!env.contains(key), "{key}");
    }
    assert!(!old_dir.join("takeover.json").exists());
    let info = result(&sb, &s, "task.session", json!({"id":id}));
    assert_eq!(info["driving"], true);
    assert_eq!(info["live"], true);
}
#[test]
fn missing_identity_and_remote_refusals_leave_the_attempt_running() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let before = task(&sb, &id);
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    store
        .update_current(&id, 1.0, |t| {
            t["harnessSession"] = Value::Null;
            Ok(())
        })
        .unwrap();
    let r = sb.http(&s, "task.takeover", json!({"id":id}));
    assert_eq!(r.json()["error"]["code"], "conflict", "{}", r.body);
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("needs the agent's session id")
    );
    assert_eq!(task(&sb, &id)["state"], "running");
    assert_eq!(task(&sb, &id)["run"], before["run"]);
    store
        .update_current(&id, 2.0, |t| {
            t["harnessSession"] = before["harnessSession"].clone();
            t["run"]["host"] = json!("remote.invalid");
            Ok(())
        })
        .unwrap();
    let r = sb.http(&s, "task.takeover", json!({"id":id}));
    assert_eq!(r.json()["error"]["code"], "conflict", "{}", r.body);
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("remote")
    );
    store
        .update_current(&id, 3.0, |t| {
            t["run"].as_object_mut().unwrap().remove("host");
            Ok(())
        })
        .unwrap();
    result(&sb, &s, "task.stop", json!({"id":id}));
    assert!(sb.wait_until(WAIT, || task(&sb, &id)["state"] == "stopped"));
}

#[test]
fn two_takeovers_have_one_winner_and_hand_back_queues_a_resumed_turn_once() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let barrier = std::sync::Barrier::new(2);
    let replies = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            sb.http(&s, "task.takeover", json!({"id":id}))
        });
        barrier.wait();
        let second = sb.http(&s, "task.takeover", json!({"id":id}));
        [first.join().unwrap(), second]
    });
    assert_eq!(
        replies.iter().filter(|r| r.status == 200).count(),
        1,
        "{replies:?}"
    );
    assert_eq!(
        replies
            .iter()
            .filter(|r| r.json()["error"]["code"] == "conflict")
            .count(),
        1,
        "{replies:?}"
    );
    let before = task(&sb, &id);
    let dir = PathBuf::from(before["run"]["dir"].as_str().unwrap());
    // Keep the verification turn observable in the queue instead of letting the drain launch it.
    fs::write(
        sb.pacer_home().join(".test-machine.json"),
        r#"{"pressure":4,"load_per_core":1000}"#,
    )
    .unwrap();
    let reply = result(&sb, &s, "task.hand_back", json!({"id":id}));
    assert_eq!(reply["state"], "handed_back");
    assert!(dir.join("exit").exists());
    let after = task(&sb, &id);
    assert_eq!(after["state"], "queued", "{after}");
    assert_eq!(after["harnessResume"], before["harnessSession"]);
    assert!(
        after["resumeTurn"]["text"]
            .as_str()
            .unwrap()
            .contains("Verify the work")
    );
    let again = sb.http(&s, "task.hand_back", json!({"id":id}));
    assert_eq!(again.json()["error"]["code"], "conflict", "{}", again.body);
}

fn crash_request(sb: &Sandbox, service: &mut Service, op: &str, id: &str, point: &str) {
    fs::write(sb.pacer_home().join(".test-takeover-pause"), point).unwrap();
    let paused = std::thread::scope(|scope| {
        let request = scope.spawn(|| sb.http(service, op, json!({"id":id})));
        let paused = sb.wait_until(WAIT, || {
            fs::read_to_string(sb.pacer_home().join(".test-takeover-paused"))
                .is_ok_and(|s| s == point)
        });
        // Only this sandbox's service PID; the wrapper/PTY must survive the crash.
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(service.pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        )
        .unwrap();
        let _ = request.join();
        paused
    });
    assert!(service.kill_hard(Duration::from_secs(5)).is_some());
    fs::remove_file(sb.pacer_home().join(".test-takeover-pause")).unwrap();
    assert!(paused, "did not reach {point}: {}", task(sb, id));
}

#[test]
fn service_crash_after_stop_or_before_pty_settles_partial_on_restart() {
    for point in ["after-stop", "before-pty"] {
        let sb = setup();
        let mut service = sb.serve();
        let id = delegate(&sb, &service);
        let _hosts = Hosts(sb.pacer_home().join("runs"));
        crash_request(&sb, &mut service, "task.takeover", &id, point);
        let crashed = task(&sb, &id);
        assert_eq!(crashed["takeover"]["state"], "starting");
        assert_eq!(
            crashed["state"],
            if point == "after-stop" {
                "stopped"
            } else {
                "running"
            }
        );
        let _restarted = sb.serve();
        // No task.session/attach/read operation triggers recovery.
        assert!(
            sb.wait_until(WAIT, || task(&sb, &id)["state"] == "partial"),
            "{}",
            task(&sb, &id)
        );
        let settled = task(&sb, &id);
        assert_eq!(settled["takeover"]["state"], "ended");
        assert!(
            settled["result"]["report"]
                .as_str()
                .unwrap()
                .contains("no live PTY")
        );
        assert!(settled["run"].is_null());
    }
}

#[test]
fn service_crash_after_pty_launch_adopts_host_without_structured_attempt_recovery() {
    let sb = setup();
    let mut service = sb.serve();
    let id = delegate(&sb, &service);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    crash_request(&sb, &mut service, "task.takeover", &id, "after-pty");
    let crashed = task(&sb, &id);
    assert_eq!(crashed["takeover"]["state"], "starting");
    // A stopped transition with already-live host evidence must restore running,
    // not leave a stopped task marked as driving.
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(&id, 1.0, |t| {
            t["state"] = json!("stopped");
            Ok(())
        })
        .unwrap();
    let restarted = sb.serve();
    assert!(
        sb.wait_until(WAIT, || task(&sb, &id)["takeover"]["state"] == "driving"),
        "{}",
        task(&sb, &id)
    );
    assert_eq!(task(&sb, &id)["run"], crashed["run"]);
    assert_eq!(
        result(&sb, &restarted, "task.session", json!({"id":id}))["live"],
        true
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(task(&sb, &id)["state"], "running");
}

#[test]
fn service_crash_between_hand_back_partial_and_resume_queues_exactly_once() {
    for point in ["after-hand-back-claim", "after-partial", "after-resume"] {
        let sb = setup();
        let mut service = sb.serve();
        let id = delegate(&sb, &service);
        let _hosts = Hosts(sb.pacer_home().join("runs"));
        result(&sb, &service, "task.takeover", json!({"id":id}));
        fs::write(
            sb.pacer_home().join(".test-machine.json"),
            r#"{"pressure":4,"load_per_core":1000}"#,
        )
        .unwrap();
        crash_request(&sb, &mut service, "task.hand_back", &id, point);
        assert_eq!(
            task(&sb, &id)["state"],
            match point {
                "after-hand-back-claim" => "running",
                "after-partial" => "partial",
                _ => "queued",
            }
        );
        assert_eq!(task(&sb, &id)["takeover"]["state"], "handing_back");
        if point == "after-resume" {
            // A fast verification attempt can settle before liveness sees the queued
            // turn. The runner removes these transient fields on settle; durable
            // feedback must still prevent a second verification turn.
            let mut store = TaskStore::open(sb.pacer_home()).unwrap();
            store
                .update_current(&id, 1.0, |t| {
                    t["state"] = json!("running");
                    Ok(())
                })
                .unwrap();
            store
                .update_current(&id, 2.0, |t| {
                    t["state"] = json!("partial");
                    t.as_object_mut().unwrap().remove("resumeTurn");
                    t.as_object_mut().unwrap().remove("harnessResume");
                    Ok(())
                })
                .unwrap();
        }
        let mut restarted = sb.serve();
        assert!(
            sb.wait_until(WAIT, || {
                let t = task(&sb, &id);
                t["state"]
                    == (if point == "after-resume" {
                        "partial"
                    } else {
                        "queued"
                    })
                    && t["takeover"]["state"] == "ended"
            }),
            "{}",
            task(&sb, &id)
        );
        let queued = task(&sb, &id);
        if point != "after-resume" {
            assert_eq!(queued["harnessResume"], queued["harnessSession"]);
        } else {
            assert!(queued["resumeTurn"].is_null());
        }
        assert_eq!(
            queued["brief"]["feedback"]
                .as_str()
                .unwrap()
                .matches("Verify the work")
                .count(),
            1
        );
        // A second service life and periodic ticks cannot request another turn.
        assert!(restarted.kill_hard(Duration::from_secs(5)).is_some());
        let again = sb.serve();
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(task(&sb, &id)["resumeTurn"], queued["resumeTurn"]);
        assert_eq!(task(&sb, &id)["brief"], queued["brief"]);
        assert_eq!(
            sb.http(&again, "task.hand_back", json!({"id":id})).json()["error"]["code"],
            "conflict"
        );
    }
}
