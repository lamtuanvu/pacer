#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
#[path = "support/c5_oracle.rs"]
mod oracle;

#[test]
fn messages_keep_the_senders_local_identity_and_timeout_exits_two() {
    for core in [false, true] {
        let mut sb = Sandbox::new(if core {
            Opts::core_on()
        } else {
            Opts::core_off()
        });
        if core {
            oracle::ts_core(&mut sb);
        }
        sb.set_env("PACER_PLANNER_SESSION", "c5-sender");
        let out = sb.cli(&[
            "msg",
            "send",
            "external:c5-reader",
            "hello",
            "--request-id",
            "c5-send",
            "--json",
        ]);
        assert_eq!(out.code, 0, "{out:?}");
        let sent: Value = serde_json::from_str(&out.stdout).unwrap();
        assert!(
            sent["message"]["from"]
                .as_str()
                .unwrap()
                .contains("c5-sender"),
            "{sent}"
        );
        for json_output in [false, true] {
            let mut args = vec![
                "msg",
                "send",
                "external:c5-reader",
                "no reply",
                "--wait",
                "--timeout",
                "1",
            ];
            if json_output {
                args.push("--json");
            }
            let waited = sb.cli(&args);
            assert_eq!(
                waited.code, 2,
                "core={core}, json={json_output}: {waited:?}"
            );
            if json_output {
                let result: Value = serde_json::from_str(&waited.stdout)
                    .unwrap_or_else(|e| panic!("core={core}: {e}: {waited:?}"));
                assert_eq!(result["reply"]["timedOut"], true, "{waited:?}");
                assert_eq!(result["sent"]["message"]["from"], "external:c5-sender");
                assert_eq!(result["sent"]["message"]["body"], "no reply");
            } else {
                assert_eq!(waited.stdout.trim(), "(no messages)");
            }
        }
        let log = sb.cli(&["msg", "inbox", "--json"]);
        assert_eq!(log.code, 0, "{log:?}");
        let policy = sb.cli(&["msg", "policy", "--json"]);
        assert_eq!(policy.code, 0, "{policy:?}");
    }
}

#[test]
fn core_on_waited_send_accepts_typescript_single_dash_text() {
    let mut sb = Sandbox::new(Opts::core_on());
    oracle::ts_core(&mut sb);
    sb.set_env("PACER_PLANNER_SESSION", "c5-sender");
    for body in ["-x", "-h", "single-dash -words and -h"] {
        for json_output in [false, true] {
            let mut args = vec![
                "msg",
                "send",
                "external:c5-reader",
                body,
                "--wait",
                "--timeout",
                "1",
            ];
            if json_output {
                args.push("--json");
            }
            let out = sb.cli(&args);
            assert_eq!(out.code, 2, "{body}, json={json_output}: {out:?}");
            if json_output {
                let value: Value = serde_json::from_str(&out.stdout).unwrap();
                assert_eq!(value["reply"]["timedOut"], true);
                assert_eq!(value["sent"]["message"]["body"], body);
            } else {
                assert_eq!(out.stdout.trim(), "(no messages)", "{out:?}");
            }
        }
    }
}

#[test]
fn core_on_send_retains_typescript_option_and_usage_errors() {
    let mut sb = Sandbox::new(Opts::core_on());
    let source = oracle::ts_core(&mut sb);
    sb.set_env("PACER_PLANNER_SESSION", "c5-sender");
    for tail in [
        vec!["--wait", "--wait"],
        vec!["--wait=true"],
        vec!["--wait", "--"],
        vec!["--wait", "--json", "--json"],
        vec!["--wait", "--timeout", ""],
        vec!["--wait", "--timeout"],
        vec!["--wait", "extra positional"],
    ] {
        let mut args = vec!["msg", "send", "external:c5-reader", "-h"];
        args.extend(tail);
        let mut direct = vec![source.as_str()];
        direct.extend(args.iter().copied());
        let expected = sb.run_on_path(oracle::bun().to_str().unwrap(), &direct);
        let actual = sb.cli(&args);
        assert_eq!(actual.code, expected.code, "{args:?}: {actual:?}");
        assert_eq!(actual.stdout, expected.stdout, "{args:?}");
        assert_eq!(actual.stderr, expected.stderr, "{args:?}");
    }
}

#[test]
fn core_on_waited_send_cancellation_reaps_core_and_preserves_signal_status() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    // Abrupt death additionally checks the pipe lifeline, not just handlers.
    for signal in [
        Signal::SIGTERM,
        Signal::SIGINT,
        Signal::SIGHUP,
        Signal::SIGKILL,
    ] {
        let mut sb = Sandbox::new(Opts::core_on());
        oracle::ts_core(&mut sb);
        sb.set_env("PACER_PLANNER_SESSION", "c5-sender");
        assert_eq!(sb.cli(&["msg", "inbox", "--json"]).code, 0);
        let sender = sb.terminal_cli(
            &[
                "msg",
                "send",
                "external:c5-reader",
                "cancel me",
                "--wait",
                "--timeout",
                "600",
            ],
            Stdio::null(),
        );
        let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
        assert!(sb.wait_until(Duration::from_secs(8), || {
            !pacer_store::messages::inbox(&mut store, "external:c5-reader", false, None)
                .unwrap()
                .is_empty()
        }));
        // Capture the actual TS PID via the process tree before cancellation.
        let processes = std::process::Command::new("/bin/ps")
            .args(["-axo", "pid=,ppid="])
            .output()
            .unwrap();
        let pids: Vec<i32> = String::from_utf8_lossy(&processes.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse::<i32>().ok()?;
                let parent = fields.next()?.parse::<u32>().ok()?;
                (parent == sender.pid()).then_some(pid)
            })
            .collect();
        assert!(pids.len() >= 2, "missing core/watchdog: {pids:?}");
        kill(Pid::from_raw(sender.pid() as i32), signal).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            match nix::sys::wait::waitpid(
                Pid::from_raw(sender.pid() as i32),
                Some(nix::sys::wait::WaitPidFlag::WNOHANG),
            )
            .unwrap()
            {
                nix::sys::wait::WaitStatus::StillAlive => {}
                status => break status,
            }
            assert!(Instant::now() < deadline, "front door did not terminate");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status,
            nix::sys::wait::WaitStatus::Signaled(Pid::from_raw(sender.pid() as i32), signal, false)
        );
        assert!(
            sb.wait_until(Duration::from_secs(5), || pids.iter().all(|pid| kill(
                Pid::from_raw(*pid),
                None
            )
            .is_err())),
            "surviving core/watchdog: {pids:?}"
        );
    }
}

#[test]
fn core_trapping_cancellation_is_killed_after_front_door_abrupt_death() {
    use nix::{
        sys::signal::{Signal, kill, killpg},
        unistd::{Pid, getpgid},
    };
    use std::{process::Stdio, time::Duration};

    // Also clean up the owned group if a regression leaves the stub alive.
    struct CoreGroup(Pid);
    impl Drop for CoreGroup {
        fn drop(&mut self) {
            let _ = killpg(self.0, Signal::SIGKILL);
        }
    }

    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        let mut sb = Sandbox::new(Opts::core_on());
        let ready = sb.pacer_home().join("trapping-core.pid");
        let trapped = sb.pacer_home().join("trapping-core.signal");
        let script = sb.pacer_home().join("trapping-core.js");
        std::fs::write(
            &script,
            format!(
                r#"import {{ writeFileSync }} from 'node:fs';
for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP']) {{
    process.on(signal, () => writeFileSync({}, signal));
}}
setInterval(() => {{}}, 1000);
writeFileSync({}, String(process.pid));
"#,
                json!(trapped),
                json!(ready),
            ),
        )
        .unwrap();
        sb.set_env(
            "PACER_CORE_ARGV",
            &json!([oracle::bun(), script]).to_string(),
        );
        let mut sender = sb.terminal_cli(
            &[
                "msg",
                "send",
                "external:c5-reader",
                "trap cancellation",
                "--wait",
            ],
            Stdio::null(),
        );
        assert!(sb.wait_until(Duration::from_secs(5), || ready.is_file()));
        let core = Pid::from_raw(std::fs::read_to_string(&ready).unwrap().parse().unwrap());
        let group = CoreGroup(getpgid(Some(core)).unwrap());
        let door = Pid::from_raw(sender.pid() as i32);
        kill(door, signal).unwrap();
        // Acknowledgement proves the core received and survived the forwarded
        // signal, and that the watchdog's mask did not leak into the core.
        assert!(sb.wait_until(Duration::from_secs(1), || trapped.is_file()));
        assert_eq!(std::fs::read_to_string(&trapped).unwrap(), signal.as_str());
        assert!(
            kill(core, None).is_ok(),
            "core did not survive cancellation"
        );
        kill(door, Signal::SIGKILL).unwrap();
        assert_eq!(sender.wait(Duration::from_secs(1)), Some(-1));
        assert!(
            sb.wait_until(Duration::from_secs(5), || {
                kill(core, None).is_err() && kill(group.0, None).is_err()
            }),
            "surviving core {core} or watchdog {} after {signal} then SIGKILL",
            group.0,
        );
    }
}

#[test]
fn replied_message_waits_exit_zero_in_both_core_modes() {
    use std::time::{Duration, Instant};
    for core in [false, true] {
        for json_output in [false, true] {
            let mut sb = Sandbox::new(if core {
                Opts::core_on()
            } else {
                Opts::core_off()
            });
            if core {
                oracle::ts_core(&mut sb);
            }
            sb.set_env("PACER_PLANNER_SESSION", "c5-sender");
            // Initialize the shared schema before starting the concurrent sender.
            assert_eq!(sb.cli(&["msg", "inbox", "--json"]).code, 0);
            std::thread::scope(|scope| {
                let sender = scope.spawn(|| {
                    let mut args = vec![
                        "msg",
                        "send",
                        "external:c5-reader",
                        "please reply",
                        "--wait",
                        "--timeout",
                        "10",
                    ];
                    if json_output {
                        args.push("--json");
                    }
                    sb.cli(&args)
                });
                let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(8);
                let message = loop {
                    let inbox =
                        pacer_store::messages::inbox(&mut store, "external:c5-reader", false, None)
                            .unwrap();
                    if let Some(message) = inbox.first() {
                        break message.clone();
                    }
                    assert!(
                        Instant::now() < deadline,
                        "sender never delivered its message"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                };
                assert_eq!(message["from"], "external:c5-sender");
                pacer_store::messages::insert(
                    &mut store,
                    &pacer_store::messages::NewMessage {
                        task_id: None,
                        root_id: message["rootId"].as_str().unwrap(),
                        from: "external:c5-reader",
                        to: "external:c5-sender",
                        kind: "answer",
                        body: "reader replied",
                        reply_to: message["id"].as_str(),
                        request_id: None,
                        held: false,
                    },
                    pacer_foundation::ctx::unix_now(),
                )
                .unwrap();
                let out = sender.join().unwrap();
                assert_eq!(out.code, 0, "core={core}, json={json_output}: {out:?}");
                if json_output {
                    let result: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(result["reply"]["timedOut"], false, "{out:?}");
                    assert_eq!(result["reply"]["messages"][0]["body"], "reader replied");
                } else {
                    assert!(out.stdout.contains("reader replied"), "{out:?}");
                }
            });
        }
    }
}

#[test]
fn watch_drains_a_finished_tasks_log_then_settles() {
    let sb = Sandbox::new(Opts::core_off());
    let id = "t-20261214-000000-c501";
    let dir = sb.scratch("finished-run");
    std::fs::write(dir.join("stdout"), "watch evidence\n").unwrap();
    std::fs::write(dir.join("stderr"), "").unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"title":"watch","state":"done","createdAt":1000,"updatedAt":1000,"brief":{"goal":"watch","repo":sb.repo()},"attempts":[],"run":{"dir":dir,"attempt":1},"summary":"finished"}),1000.0).unwrap();
    let out = sb.cli(&["watch", id, "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let events: Vec<Value> = out
        .stdout
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(events.first().unwrap()["type"], "state");
    assert!(
        events.iter().any(|e| e["type"] == "output"
            && e["text"]
                .as_str()
                .is_some_and(|s| s.contains("watch evidence"))),
        "{events:?}"
    );
    assert_eq!(events.last().unwrap()["type"], "settled");
    let tree = sb.cli(&["tree", id, "--json"]);
    assert_eq!(tree.code, 0, "{tree:?}");
    assert!(tree.stdout.contains(id));
}

#[test]
fn marked_pty_callers_never_receive_human_message_authority() {
    use std::{os::fd::AsFd, process::Stdio};
    for (marker, value, participant) in [
        ("AI_AGENT", "1", "external:local"),
        ("OPENCODE", "1", "external:local"),
        ("CURSOR_AGENT", "1", "external:local"),
        ("CODEX_THREAD_ID", "c5-thread", "external:codex:c5-thread"),
        ("CLAUDECODE", "1", "external:claude-code"),
        ("CODEX_SANDBOX", "1", "external:codex"),
        ("PACER_PLANNER_SESSION", "c5-planner", "external:c5-planner"),
    ] {
        let mut sb = Sandbox::new(Opts::core_off());
        sb.set_env(marker, value);
        let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
        let mut held_id = String::new();
        for held in [false, true] {
            let (message, _) = pacer_store::messages::insert(
                &mut store,
                &pacer_store::messages::NewMessage {
                    task_id: None,
                    root_id: "human",
                    from: "external:sender",
                    to: "human",
                    kind: "message",
                    body: "private human inbox",
                    reply_to: None,
                    request_id: None,
                    held,
                },
                1000.0,
            )
            .unwrap();
            if held {
                held_id = message["id"].as_str().unwrap().to_owned();
            }
        }
        let pty = nix::pty::openpty(None, None).unwrap();
        let input = || Stdio::from(pty.slave.as_fd().try_clone_to_owned().unwrap());
        let inbox = sb.cli_with_input(&["msg", "inbox", "--json"], input());
        assert_eq!(inbox.code, 0, "{marker}: {inbox:?}");
        assert_eq!(
            serde_json::from_str::<Value>(&inbox.stdout).unwrap()["participant"],
            participant,
            "{marker}"
        );
        assert!(!inbox.stdout.contains("private human inbox"), "{inbox:?}");
        let confirm = sb.cli_with_input(&["msg", "confirm", &held_id, "--json"], input());
        assert_eq!(confirm.code, 2, "{marker}: {confirm:?}");
        assert!(
            confirm.stderr.contains("Only the human"),
            "{marker}: {confirm:?}"
        );
        assert_eq!(
            pacer_store::messages::get(&mut store, &held_id)
                .unwrap()
                .unwrap()["status"],
            "held"
        );
    }
}

#[test]
fn cwd_only_executor_identity_precedes_planner_and_tty() {
    use std::{os::fd::AsFd, process::Stdio};
    for core in [false, true] {
        for orca in [false, true] {
            for planner in [false, true] {
                for nested in [false, true] {
                    let mut sb = Sandbox::new(Opts {
                        strategy_yaml: Some(
                            "planner: codex\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n".into(),
                        ),
                        ..if core {
                            Opts::core_on()
                        } else {
                            Opts::core_off()
                        }
                    });
                    let real_home = sb.pacer_home().canonicalize().unwrap();
                    sb.set_env("PACER_HOME", real_home.to_str().unwrap());
                    if core {
                        oracle::ts_core(&mut sb);
                    }
                    let root = if orca {
                        sb.home().join(
                            "orca/workspaces/fixture/pacer-t-20261214-000000-c501-claude-code",
                        )
                    } else {
                        sb.pacer_home()
                            .join("worktrees/fixture/t-20261214-000000-c501")
                    };
                    let cwd = if nested { root.join("a/b") } else { root };
                    std::fs::create_dir_all(&cwd).unwrap();
                    sb.set_cwd(cwd);
                    if planner {
                        sb.set_env("PACER_PLANNER_SESSION", "c5-planner");
                    }
                    let pty = nix::pty::openpty(None, None).unwrap();
                    for args in [
                        vec!["msg", "inbox", "--json"],
                        vec!["msg", "send", "external:reader", "hello", "--json"],
                    ] {
                        let out = sb.cli_with_input(
                            &args,
                            Stdio::from(pty.slave.as_fd().try_clone_to_owned().unwrap()),
                        );
                        assert_eq!(
                            out.code, 2,
                            "core={core}, orca={orca}, nested={nested}, planner={planner}: {out:?}"
                        );
                        assert!(
                            out.stderr.contains("Executor identity is unknown"),
                            "{out:?}"
                        );
                    }
                    sb.set_env("PACER_TASK_ID", "t-20261214-000000-c501");
                    let identified = sb.cli_with_input(
                        &["msg", "inbox", "--json"],
                        Stdio::from(pty.slave.as_fd().try_clone_to_owned().unwrap()),
                    );
                    assert_eq!(identified.code, 0, "{identified:?}");
                    assert_eq!(
                        serde_json::from_str::<Value>(&identified.stdout).unwrap()["participant"],
                        "task:t-20261214-000000-c501"
                    );
                }
            }
        }
    }
}

#[test]
fn only_an_unmarked_interactive_caller_uses_the_local_human_path() {
    use std::{os::fd::AsFd, process::Stdio};
    let sb = Sandbox::new(Opts::core_off());
    let plain = sb.cli(&["msg", "inbox", "--json"]);
    assert_eq!(plain.code, 0, "{plain:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&plain.stdout).unwrap()["participant"],
        "external:local"
    );
    let pty = nix::pty::openpty(None, None).unwrap();
    let interactive = sb.cli_with_input(
        &["msg", "inbox", "--json"],
        Stdio::from(pty.slave.as_fd().try_clone_to_owned().unwrap()),
    );
    assert_eq!(interactive.code, 0, "{interactive:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&interactive.stdout).unwrap()["participant"],
        "human"
    );
}
