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
