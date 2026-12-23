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
 --resume*) printf 'takeover-pty-output\n'
 printf '%s\n' "$@" > "$PACER_RUN_DIR/resume.argv"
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
    assert!(sb.wait_until(WAIT, || {
        ["resume.argv", "resume.cwd", "resume.env"]
            .iter()
            .all(|f| fs::read_to_string(dir.join(f)).is_ok_and(|t| !t.is_empty()))
    }));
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

/// An owned CLI viewer whose stdout can be observed before the attempt settles.
struct JournalViewer {
    child: std::process::Child,
    output: PathBuf,
    errors: PathBuf,
}
impl JournalViewer {
    fn start(sb: &Sandbox, id: &str) -> Self {
        Self::start_args(sb, &["attach", id], 1)
    }
    fn start_args(sb: &Sandbox, args: &[&str], port: u16) -> Self {
        use std::process::{Command, Stdio};
        // Sandbox::new already built and guarded this private test-seams binary.
        let binary = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("pacer-test-seams");
        let output = sb.scratch("viewer").join("stdout");
        let errors = output.with_extension("stderr");
        let child = Command::new(binary)
            .args(args)
            .env_clear()
            .env("HOME", sb.home())
            .env("PACER_HOME", sb.pacer_home())
            .env("PACER_LOGIN_ENV", "off")
            .env("PACER_CORE", "off")
            .env("PACER_PORT", port.to_string())
            .env("PACER_NO_SELF_REPAIR", "1")
            .env("PACER_NO_UPDATE_CHECK", "1")
            .env("PACER_DISCOVERY", "off")
            .env("PACER_RUNTIME_DIR", sb.scratch("viewer-runtime"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", sb.stubs_dir().display()),
            )
            .current_dir(sb.repo())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output).unwrap())
            .stderr(fs::File::create(&errors).unwrap())
            .spawn()
            .unwrap();
        Self {
            child,
            output,
            errors,
        }
    }
    fn text(&self) -> String {
        fs::read_to_string(&self.output).unwrap_or_default()
    }
}
impl Drop for JournalViewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn structured_attach_streams_read_only_then_exits_when_the_attempt_settles() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let before = task(&sb, &id);
    let dir = PathBuf::from(before["run"]["dir"].as_str().unwrap());
    let info = result(&sb, &s, "task.session", json!({"id":id}));
    assert_eq!(info["host"], "builtin");
    assert_eq!(info["view"], "journal");
    assert_eq!(info["live"], true);
    assert_eq!(info["driving"], false);
    assert_eq!(
        info["capabilities"],
        json!({"snapshot":false,"control":false,"record":true,"resize":false})
    );
    assert_eq!(info["controller"], Value::Null);
    assert_eq!(info["active"], Value::Null);
    assert_eq!(info["viewers"], 0);
    assert!(!info["targets"].as_array().unwrap().contains(&json!("app")));
    assert!(info["targets"].as_array().unwrap().contains(&json!("here")));
    assert_eq!(
        result(&sb, &s, "task.attach", json!({"id":id,"target":"app"})),
        json!({"opened":false,"command":format!("pacer attach {id}")})
    );
    let refused = sb.cli(&["attach", &id, "--control"]);
    assert_eq!(refused.code, 2, "{refused:?}");
    assert!(refused.stderr.contains("This attempt has no PTY recording"));
    assert_eq!(task(&sb, &id)["run"], before["run"]);
    let replay = sb.cli(&["attach", &id, "--replay"]);
    assert_eq!(replay.code, 0, "{replay:?}");
    assert!(replay.stdout.contains("session_id"));
    let mut viewer = JournalViewer::start(&sb, &id);
    assert!(sb.wait_until(WAIT, || viewer.text().contains("session_id")));
    assert!(viewer.child.try_wait().unwrap().is_none());
    assert_eq!(task(&sb, &id)["state"], "running");
    // Only the operation interrupts the driver; the viewer never takes a control lease.
    result(&sb, &s, "task.stop", json!({"id":id}));
    assert!(sb.wait_until(WAIT, || dir.join("exit").exists()));
    assert!(sb.wait_until(WAIT, || viewer.child.try_wait().unwrap().is_some()));
    assert!(viewer.child.wait().unwrap().success());
    let text = viewer.text();
    let journal = fs::read_to_string(dir.join("protocol.jsonl")).unwrap();
    let expected: Vec<Value> = journal
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let observed: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        observed, expected,
        "final journal tail must be rendered once"
    );
    let info = result(&sb, &s, "task.session", json!({"id":id}));
    assert_eq!(info["view"], "journal");
    assert_eq!(info["live"], false);
    let offline = sb.cli(&["attach", &id]);
    assert_eq!(offline.code, 0, "{offline:?}");
    assert_eq!(offline.stdout, text);
}

#[test]
fn takeover_replaces_journal_with_pty_and_historical_attach_stays_on_the_journal() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let attempt = task(&sb, &id)["run"]["attempt"]
        .as_u64()
        .unwrap()
        .to_string();
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let mut viewer = JournalViewer::start(&sb, &id);
    assert!(sb.wait_until(WAIT, || viewer.text().contains("session_id")));
    result(&sb, &s, "task.takeover", json!({"id":id}));
    assert!(sb.wait_until(WAIT, || viewer.child.try_wait().unwrap().is_some()));
    assert!(viewer.child.wait().unwrap().success());
    let info = result(&sb, &s, "task.session", json!({"id":id}));
    assert_eq!(info["host"], "builtin");
    assert_eq!(info["live"], true);
    assert_eq!(info["driving"], true);
    assert!(info.get("view").is_none());
    assert_eq!(info["capabilities"]["control"], true);
    // Like TS, the current attempt number aliases run.dir (the takeover PTY).
    let current = sb.cli(&[
        "attach",
        &id,
        "--attempt",
        &attempt,
        "--control",
        "--replay",
    ]);
    assert_eq!(current.code, 0, "{current:?}");
    assert!(!current.stdout.contains("session_id"));
    result(&sb, &s, "task.hand_back", json!({"id":id}));
    assert!(sb.wait_until(WAIT, || {
        task(&sb, &id)["run"]["attempt"]
            .as_u64()
            .is_some_and(|n| n > attempt.parse::<u64>().unwrap())
    }));
    let old = sb.cli(&["attach", &id, "--attempt", &attempt]);
    assert_eq!(old.code, 0, "{old:?}");
    assert!(old.stdout.contains("session_id"));
    let refused = sb.cli(&["attach", &id, "--attempt", &attempt, "--control"]);
    assert_eq!(refused.code, 2);
}

#[test]
fn structured_attach_follows_new_events_through_natural_completion() {
    let sb = setup();
    fs::write(
        sb.scratch("scenario").join("claude.json"),
        Scenario {
            turns: vec![vec![
                Act::text("journal-before"),
                Act::Sleep(2500),
                Act::text("journal-after"),
                Act::ok("journal-finished"),
            ]],
            ..Default::default()
        }
        .to_json()
        .to_string(),
    )
    .unwrap();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let mut viewer = JournalViewer::start(&sb, &id);
    assert!(sb.wait_until(WAIT, || viewer.text().contains("journal-before")));
    assert!(!viewer.text().contains("journal-after"));
    assert!(viewer.child.try_wait().unwrap().is_none());
    assert!(sb.wait_until(WAIT, || viewer.child.try_wait().unwrap().is_some()));
    assert!(viewer.child.wait().unwrap().success());
    assert!(viewer.text().contains("journal-after"));
    assert!(viewer.text().contains("journal-finished"));
    assert_eq!(
        result(&sb, &s, "task.session", json!({"id":id}))["live"],
        false
    );
}

#[test]
fn user_stop_ends_driving_pty_including_after_restart() {
    for restart in [false, true] {
        let sb = setup();
        let mut s = sb.serve();
        let id = delegate(&sb, &s);
        let _hosts = Hosts(sb.pacer_home().join("runs"));
        result(&sb, &s, "task.takeover", json!({"id":id}));
        let dir = PathBuf::from(task(&sb, &id)["run"]["dir"].as_str().unwrap());
        if restart {
            fs::write(sb.pacer_home().join(".test-takeover-recovery-pause"), "").unwrap();
            result(&sb, &s, "task.stop", json!({"id":id}));
            assert_eq!(task(&sb, &id)["stopPending"]["reason"], "user");
            assert!(s.kill_hard(Duration::from_secs(5)).is_some());
            fs::remove_file(sb.pacer_home().join(".test-takeover-recovery-pause")).unwrap();
            s = sb.serve();
        } else {
            result(&sb, &s, "task.stop", json!({"id":id}));
        }
        assert!(
            sb.wait_until(Duration::from_secs(12), || task(&sb, &id)["state"]
                == "stopped"),
            "{}",
            task(&sb, &id)
        );
        assert!(dir.join("exit").exists());
        let stopped = task(&sb, &id);
        assert_eq!(stopped["takeover"]["state"], "ended");
        assert!(stopped["resumeTurn"].is_null());
        assert!(stopped["run"].is_null());
    }
}

#[test]
fn user_stop_after_claim_or_before_hand_back_settlement_wins() {
    for (op, point) in [
        ("task.takeover", "after-claim"),
        ("task.takeover", "after-stop"),
        ("task.hand_back", "after-hand-back-claim"),
        ("task.hand_back", "after-partial"),
        ("task.hand_back", "after-resume"),
    ] {
        let sb = setup();
        let s = sb.serve();
        let id = delegate(&sb, &s);
        let _hosts = Hosts(sb.pacer_home().join("runs"));
        if op == "task.hand_back" {
            result(&sb, &s, "task.takeover", json!({"id":id}));
        }
        fs::write(
            sb.pacer_home().join(".test-machine.json"),
            r#"{"pressure":4,"load_per_core":1000}"#,
        )
        .unwrap();
        fs::write(sb.pacer_home().join(".test-takeover-pause"), point).unwrap();
        let reply = std::thread::scope(|scope| {
            let request = scope.spawn(|| sb.http(&s, op, json!({"id":id})));
            assert!(sb.wait_until(WAIT, || {
                fs::read_to_string(sb.pacer_home().join(".test-takeover-paused"))
                    .is_ok_and(|p| p == point)
            }));
            // Call the native stop operation on a separate runtime while the
            // HTTP worker is held at the synchronous crash-injection boundary.
            let ctx = pacer_foundation::Ctx::with(
                sb.home(),
                sb.pacer_home(),
                Default::default(),
                pacer_foundation::ctx::unix_now(),
            );
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(pacer_task_ops::task_stop_ops::task_stop_native(
                &ctx,
                json!({"id":id}),
            ))
            .unwrap();
            fs::remove_file(sb.pacer_home().join(".test-takeover-pause")).unwrap();
            request.join().unwrap()
        });
        assert!(
            reply.status == 200 || reply.json()["error"]["code"] == "conflict",
            "{reply:?}"
        );
        assert!(
            sb.wait_until(Duration::from_secs(12), || task(&sb, &id)["state"]
                == "stopped"),
            "{point}: {}",
            task(&sb, &id)
        );
        let stopped = task(&sb, &id);
        assert!(stopped["resumeTurn"].is_null(), "{stopped}");
        if op == "task.takeover" {
            let dir = PathBuf::from(stopped["takeover"]["dir"].as_str().unwrap());
            assert!(!dir.join("host.launch.ready").exists());
            assert!(!dir.join("resume.argv").exists());
        }
    }
}

/// Whether the service answers eight reads, a moment apart, while `op` is held up; then `release`
/// lets `op` go. Returns its reply and what the reads showed.
fn answers_while_held(
    (sb, s, id): (&Sandbox, &Service, &str),
    (op, params): (&str, Value),
    held: &dyn Fn() -> bool,
    release: impl FnOnce(),
) -> (pacer_acceptance::HttpReply, bool) {
    std::thread::scope(|scope| {
        let request = scope.spawn(|| sb.http(s, op, params));
        assert!(sb.wait_until(WAIT, held));
        let reads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::sleep(Duration::from_millis(250));
                scope.spawn(|| sb.http(s, "task.get", json!({"id":id})).status)
            })
            .collect();
        let done = sb.wait_until(Duration::from_secs(10), || {
            reads.iter().all(std::thread::ScopedJoinHandle::is_finished)
        });
        assert!(!request.is_finished(), "{op} was not held up");
        // Let it go before any join, or a frozen service keeps this test too.
        release();
        let all = reads.into_iter().all(|r| r.join().is_ok_and(|s| s == 200));
        (request.join().unwrap(), done && all)
    })
}

/// A takeover waits for the attempt it ends; the service goes on meanwhile. It once waited on an
/// async worker, which could leave nobody polling the runtime: every request and every loop stood
/// still, supervision among them, and an attempt left to supervision never ended.
#[test]
fn the_service_goes_on_while_a_takeover_waits() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let pause = sb.pacer_home().join(".test-takeover-pause");
    fs::write(&pause, "after-claim").unwrap();
    let (reply, went_on) = answers_while_held(
        (&sb, &s, &id),
        ("task.takeover", json!({"id":id})),
        &|| sb.pacer_home().join(".test-takeover-paused").exists(),
        || fs::remove_file(&pause).unwrap(),
    );
    assert!(went_on, "the service stood still");
    assert_eq!(reply.status, 200, "{reply:?}");
    result(&sb, &s, "task.stop", json!({"id":id}));
}

/// The same for what waits for a file lock another process holds.
#[test]
fn the_service_goes_on_while_a_stop_or_a_retry_waits_for_a_lock() {
    use pacer_foundation::lock::{LockOptions, with_lock};
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let retry = json!({"id":id, "expect_rev":1, "requestId":"r-1"});
    for (op, params, lock) in [
        ("dispatch.retry", retry, format!("work-retry-{id}")),
        (
            "plugin.disable",
            json!({"id":"pacer-usage"}),
            "plugins".into(),
        ),
        ("task.stop", json!({"id":id}), format!("task-{id}")),
    ] {
        let ctx = pacer_foundation::Ctx::with(
            sb.home(),
            sb.pacer_home(),
            Default::default(),
            pacer_foundation::ctx::unix_now(),
        );
        let (go, gone) = std::sync::mpsc::channel::<()>();
        let (locked, is_locked) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            with_lock(&ctx, &lock, LockOptions::default(), || {
                locked.send(()).unwrap();
                let _ = gone.recv_timeout(Duration::from_secs(18));
            })
            .unwrap();
        });
        is_locked.recv().unwrap();
        let (_, went_on) = answers_while_held((&sb, &s, &id), (op, params), &|| true, || {
            go.send(()).unwrap()
        });
        holder.join().unwrap();
        assert!(went_on, "{op}: the service stood still");
    }
    assert!(sb.wait_until(WAIT, || task(&sb, &id)["state"] == "stopped"));
}

/// Many slow operations at once, more than the runtime has workers and spare threads: held up by locks, by a takeover
/// and by a task that runs on. `/health`, events, reads and supervision go on.
#[test]
fn many_slow_operations_at_once_do_not_freeze_the_service() {
    use pacer_foundation::lock::{LockOptions, with_lock};
    let mut sb = setup();
    // Supervision has to settle what is stopped here.
    sb.set_env("PACER_TEST_TRACK_FAULT", "unconfirmed");
    let two = STRATEGY.replace("claude-code: {}", "claude-code: {max_tasks: 2}");
    fs::write(sb.pacer_home().join("strategy.yaml"), two).unwrap();
    let s = sb.serve();
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let taken = delegate(&sb, &s);
    let stopped = delegate(&sb, &s);
    let pause = sb.pacer_home().join(".test-takeover-pause");
    fs::write(&pause, "after-claim").unwrap();
    let mut events = sb.events(&s, None);

    let ctx = pacer_foundation::Ctx::with(
        sb.home(),
        sb.pacer_home(),
        Default::default(),
        pacer_foundation::ctx::unix_now(),
    );
    let locks = [
        format!("work-retry-{taken}"),
        "executor-settings".to_owned(),
        "plugins".to_owned(),
    ];
    let (locked, is_locked) = std::sync::mpsc::channel();
    let holders: Vec<_> = locks
        .into_iter()
        .map(|lock| {
            let (ctx, locked) = (ctx.clone(), locked.clone());
            let (go, gone) = std::sync::mpsc::channel::<()>();
            let holder = std::thread::spawn(move || {
                with_lock(&ctx, &lock, LockOptions::default(), || {
                    locked.send(()).unwrap();
                    let _ = gone.recv_timeout(Duration::from_secs(18));
                })
                .unwrap();
            });
            is_locked.recv().unwrap();
            (go, holder)
        })
        .collect();

    let tiers = result(&sb, &s, "dispatch.tierTargets.get", json!({}));
    let tiers = json!({"expectedRevision":tiers["revision"], "targets":tiers["targets"]});
    let mut slow = vec![
        ("task.takeover", json!({"id":taken})),
        ("dispatch.tierTargets.set", tiers),
        ("plugin.disable", json!({"id":"pacer-usage"})),
    ];
    for n in 0..60 {
        let request = json!({"id":taken, "expect_rev":1, "requestId":format!("r-{n}")});
        slow.push(("dispatch.retry", request));
    }
    std::thread::scope(|scope| {
        let (sb, s) = (&sb, &s);
        let wait = json!({"id":stopped, "timeout_s":17});
        let waited = scope.spawn(move || sb.http(s, "task.wait", wait));
        let held: Vec<_> = slow
            .into_iter()
            .map(|(op, params)| (op, scope.spawn(move || sb.http(s, op, params))))
            .collect();
        std::thread::sleep(Duration::from_secs(2));
        // Everything below is asked while they wait, each within its own few seconds.
        let within = |what: &str, ask: &dyn Fn() -> bool| {
            let asked = std::time::Instant::now();
            let ok = ask();
            (
                what.to_owned(),
                ok && asked.elapsed() < Duration::from_secs(4),
            )
        };
        let mut seen = vec![
            within("health", &|| {
                let health = sb.http_raw(s, "GET", "/health").json();
                health["ok"] == true && health["backendLagS"].as_f64().unwrap() < 4.0
            }),
            within("read", &|| {
                sb.http(s, "task.get", json!({"id":stopped})).status == 200
            }),
            within("stop", &|| {
                sb.http(s, "task.stop", json!({"id":stopped})).status == 200
            }),
        ];
        let settled = sb.wait_until(Duration::from_secs(8), || {
            task(sb, &stopped)["state"] == "stopped"
        });
        seen.push(("supervision".into(), settled));
        let told = sb.wait_until(Duration::from_secs(4), || waited.is_finished());
        seen.push(("task.wait".into(), told));
        let told = std::iter::from_fn(|| events.next_event(Duration::from_secs(3)))
            .take(50)
            .any(|e| e.data.contains(&stopped) && e.data.contains("\"stopped\""));
        seen.push(("events".into(), told));
        let done: Vec<_> = held
            .iter()
            .filter(|(_, request)| request.is_finished())
            .map(|(op, _)| *op)
            .collect();
        // Let them all go before any assertion.
        fs::remove_file(&pause).unwrap();
        for (go, holder) in holders {
            let _ = go.send(());
            holder.join().unwrap();
        }
        let replies: Vec<_> = held
            .into_iter()
            .map(|(op, request)| (op, request.join().unwrap()))
            .collect();
        assert!(seen.iter().all(|(_, ok)| *ok), "{seen:?}");
        assert!(done.is_empty(), "not held up: {done:?}");
        // The retries queue for one lock, so some may run out of time. The two settings writes may
        // meet; the later one then says that the settings changed.
        for (op, reply) in replies.iter().filter(|(op, _)| *op != "dispatch.retry") {
            let changed = *op == "dispatch.tierTargets.set" && reply.status == 409;
            assert!(reply.status == 200 || changed, "{op}: {reply:?}");
        }
    });
    let _ = sb.http(&s, "task.stop", json!({"id":taken}));
}

/// A tracker that cannot confirm the end leaves the attempt to supervision, which has to settle it
/// while the takeover waits.
#[test]
fn a_takeover_of_an_attempt_that_supervision_ends_goes_through() {
    let mut sb = setup();
    sb.set_env("PACER_TEST_TRACK_FAULT", "unconfirmed");
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let asked = std::time::Instant::now();
    let taken = result(&sb, &s, "task.takeover", json!({"id":id}));
    assert_eq!(taken["state"], "driving");
    assert!(asked.elapsed() < Duration::from_secs(15));
    result(&sb, &s, "task.stop", json!({"id":id}));
}

#[test]
fn pending_user_stop_refuses_takeover() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    // Persist the accepted user stop before takeover reads. The tracker may settle it;
    // either pending or settled must refuse without ever launching an interactive host.
    result(&sb, &s, "task.stop", json!({"id":id}));
    let reply = sb.http(&s, "task.takeover", json!({"id":id}));
    assert_eq!(reply.json()["error"]["code"], "conflict", "{reply:?}");
    assert!(sb.wait_until(WAIT, || task(&sb, &id)["state"] == "stopped"));
    assert!(task(&sb, &id)["takeover"].is_null());
}

#[test]
fn native_takeover_cli_works_with_core_off() {
    let mut sb = setup();
    let s = sb.serve();
    sb.set_env("PACER_PORT", &s.port.to_string());
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let reply = sb.cli(&["takeover", &id, "--no-attach"]);
    assert_eq!(reply.code, 0, "{reply:?}");
    assert_eq!(reply.stdout.trim(), format!("pacer attach {id} --control"));
    assert!(reply.stderr.contains("Take over: driving."));
    let again = sb.cli(&["takeover", &id, "--no-attach"]);
    assert_eq!(again.code, 2, "{again:?}");
    assert_eq!(sb.cli(&["takeover"]).code, 2);
    assert_eq!(sb.cli(&["takeover", &id, "--bogus"]).code, 2);
}

#[test]
fn native_takeover_cli_automatically_attaches_to_the_pty() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    let mut viewer = JournalViewer::start_args(&sb, &["takeover", &id], s.port);
    assert!(
        sb.wait_until(WAIT, || {
            let t = task(&sb, &id);
            if t["takeover"]["state"] != "driving" {
                return false;
            }
            result(&sb, &s, "task.session", json!({"id":id}))["viewers"]
                .as_u64()
                .unwrap_or(0)
                == 1
        }),
        "stdout={} stderr={}",
        viewer.text(),
        fs::read_to_string(&viewer.errors).unwrap_or_default()
    );
    assert!(viewer.child.try_wait().unwrap().is_none());
    assert!(!viewer.text().contains("pacer attach"));
    result(&sb, &s, "task.stop", json!({"id":id}));
    assert!(sb.wait_until(WAIT, || viewer.child.try_wait().unwrap().is_some()));
    assert!(viewer.child.wait().unwrap().success());
    assert!(sb.wait_until(WAIT, || task(&sb, &id)["state"] == "stopped"));
}

/// A write between the hand-back's settlement and its verification turn (a clean-up, a slot release)
/// does not refuse the hand-back; the turn is queued once.
#[test]
fn another_write_does_not_refuse_a_hand_back() {
    let sb = setup();
    let s = sb.serve();
    let id = delegate(&sb, &s);
    let _hosts = Hosts(sb.pacer_home().join("runs"));
    result(&sb, &s, "task.takeover", json!({"id":id}));
    let pressure = r#"{"pressure":4,"load_per_core":1000}"#;
    fs::write(sb.pacer_home().join(".test-machine.json"), pressure).unwrap();
    let pause = sb.pacer_home().join(".test-takeover-pause");
    fs::write(&pause, "after-partial").unwrap();
    let reply = std::thread::scope(|scope| {
        let request = scope.spawn(|| sb.http(&s, "task.hand_back", json!({"id":id})));
        let paused = sb.pacer_home().join(".test-takeover-paused");
        let there = || fs::read_to_string(&paused).is_ok_and(|p| p == "after-partial");
        assert!(sb.wait_until(WAIT, there));
        let mut store = TaskStore::open(sb.pacer_home()).unwrap();
        let write = |t: &mut Value| {
            t["resolutionCheckedAt"] = json!(4.0);
            Ok(())
        };
        store.update_current(&id, 4.0, write).unwrap();
        fs::remove_file(&pause).unwrap();
        request.join().unwrap()
    });
    assert_eq!(reply.status, 200, "{}", reply.body);
    let after = task(&sb, &id);
    assert_eq!(after["state"], "queued", "{after}");
    assert_eq!(after["resumeTurn"]["kind"], "feedback");
    assert_eq!(after["takeover"]["state"], "ended", "{after}");
}
