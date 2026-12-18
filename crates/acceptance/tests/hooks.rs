#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::fs;

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n").unwrap();
    sb
}

/// The ledger files Claude Code's status line has filed, newest capture first.
fn claude_ledger(sb: &Sandbox) -> Vec<Value> {
    let dir = sb.pacer_home().join("usage/claude");
    let mut files: Vec<Value> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
                .collect()
        })
        .unwrap_or_default();
    files.sort_by(|a, b| {
        b["capturedAt"]
            .as_f64()
            .partial_cmp(&a["capturedAt"].as_f64())
            .unwrap()
    });
    files
}

#[test]
fn corrupt_ledger_file_is_silent_and_capture_is_atomic() {
    let sb = setup();
    // A damaged ledger file in the way of a capture is replaced, never reported.
    fs::create_dir_all(sb.pacer_home().join("usage/claude")).unwrap();
    let first = sb.hook(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage": 11}}}).to_string(),
    );
    assert_eq!(first.code, 0);
    let id = claude_ledger(&sb)[0]["owner"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(
        sb.pacer_home().join(format!("usage/claude/{id}.json")),
        "{bad",
    )
    .unwrap();
    let corrupt = sb.hook(&["statusline"], "{}");
    // The damaged file holds no reading, so the line says so; nothing is reported on stderr.
    assert_eq!((corrupt.code, corrupt.stderr.as_str()), (0, ""));
    assert!(
        corrupt.stdout.contains("usage unknown"),
        "{}",
        corrupt.stdout
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), "{bad").unwrap();
    let out = sb.hook(&["statusline"], "{bad");
    assert_eq!((out.code, out.stderr.as_str()), (0, ""));
    let out = sb.hook(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage": 23}}}).to_string(),
    );
    assert_eq!((out.code, out.stderr.as_str()), (0, ""));
    let ledger = claude_ledger(&sb);
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert_eq!(ledger[0]["schema"], 1);
    assert_eq!(ledger[0]["source"], "status-line");
    assert_eq!(ledger[0]["windows"][0]["name"], "weekly");
    assert_eq!(ledger[0]["windows"][0]["usedPct"], 23);
    assert!(ledger[0]["capturedAt"].as_f64().unwrap() > 0.0);
    assert!(!sb.marker_present());
}

#[test]
fn session_start_has_policy_budget_and_warm_start_under_100_ms() {
    let mut sb = setup();
    let offset = 1800000000.0
        - std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
    sb.set_env("PACER_TEST_CLOCK_OFFSET_S", &offset.to_string());
    let payload = json!({"session_id":"fixture", "cwd":sb.repo()}).to_string();
    let warm = sb.hook(&["session-start", "--planner", "claude-code"], &payload);
    assert_eq!(warm.code, 0);
    assert!(
        warm.stdout
            .contains("# pacer delegation policy (Claude Code is the planner)"),
        "{}",
        warm.stdout
    );
    assert!(
        warm.stdout.contains("Subscription budget status (pacer)"),
        "{}",
        warm.stdout
    );
    assert_eq!(warm.stderr, "");
    let mut timings = Vec::new();
    for _ in 0..10 {
        let start = std::time::Instant::now();
        let out = sb.hook(&["session-start", "--planner", "claude-code"], &payload);
        timings.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(out.code, 0);
        assert_eq!(out.stderr, "");
    }
    timings.sort_by(f64::total_cmp);
    eprintln!("C2 session-start warm ms: {timings:?}");
    assert!(timings[9] < 100.0, "{timings:?}");
    sb.set_env("PACER_ROLE", "executor");
    assert_eq!(
        sb.hook(&["session-start", "--planner", "claude-code"], &payload)
            .stdout,
        ""
    );
    sb.unset_env("PACER_ROLE");
    sb.set_env("PACER", "OFF");
    assert!(
        sb.hook(&["session-start", "--planner", "cursor"], "{}")
            .stdout
            .is_empty()
    );
    assert!(
        sb.hook(&["session-start", "--planner", "claude-code"], "{}")
            .stdout
            .contains("Do the work directly")
    );
}

#[test]
fn status_hook_reads_files_with_service_down_and_uses_session_account() {
    let mut sb = setup();
    sb.set_env("PACER_PORT", "1");
    let capture = sb.hook(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage": 37,"resets_at": 1900000000}}})
            .to_string(),
    );
    assert_eq!(capture.code, 0);
    assert_eq!(capture.stderr, "");
    let out = sb.hook(&["status", "--hook", "claude-code"], "{}");
    assert_eq!(out.code, 0);
    assert_eq!(out.stderr, "");
    let body: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(body["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("37%"),
        "{body}"
    );
    sb.set_env("PACER_WORK_GRANT", "pwg_fixture");
    assert_eq!(
        sb.hook(&["status", "--hook", "claude-code"], "{}").stdout,
        ""
    );
    sb.unset_env("PACER_WORK_GRANT");
    fs::write(sb.pacer_home().join("strategy.yaml"), "{bad").unwrap();
    assert_eq!(
        sb.hook(&["status", "--hook", "claude-code"], "{}").stdout,
        "{}\n"
    );
}

#[test]
fn guard_modes_fail_open_and_strict_executor_denial_is_reported() {
    let mut sb = setup();
    for planner in ["claude-code", "codex", "cursor"] {
        let out = sb.hook(&["guard", "--planner", planner], "{bad");
        assert_eq!(out.code, 0);
        assert_eq!(out.stderr, "");
        assert_eq!(
            out.stdout,
            if planner == "cursor" {
                "{\"permission\":\"allow\"}\n"
            } else {
                ""
            }
        );
    }
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_ENFORCEMENT_MODE", "strict");
    let marker = sb.pacer_home().join("denied");
    sb.set_env("PACER_CANARY_MARKER", marker.to_str().unwrap());
    let failure = sb.pacer_home().join("denial-report-failed");
    sb.set_env("PACER_GUARD_FAILURE_MARKER", failure.to_str().unwrap());
    let out = sb.hook(
        &["guard", "--planner", "claude-code"],
        r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose"}}"#,
    );
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("native subagents are blocked"));
    assert_eq!(fs::read_to_string(marker).unwrap(), "native-child.denied");
    assert!(failure.exists());
    assert_eq!(
        sb.hook(
            &["guard", "--planner", "claude-code"],
            r#"{"tool_name":"Bash"}"#
        )
        .stdout,
        ""
    );
}

#[test]
fn messaging_hooks_export_identity_deliver_context_and_release_stop() {
    use pacer_store::{
        TaskStore,
        messages::{self, NewMessage},
    };
    let mut sb = setup();
    let env_file = sb.home().join("session-env");
    sb.set_env("CLAUDE_ENV_FILE", env_file.to_str().unwrap());
    let payload = r#"{"session_id":"abc /def"}"#;
    let out = sb.hook(
        &["msg", "hook", "session", "--planner", "claude-code"],
        payload,
    );
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("Subscription budget"));
    assert_eq!(
        fs::read_to_string(&env_file).unwrap(),
        "export PACER_PLANNER_SESSION='claude-code:abc--def'\n"
    );
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let (m, _) = messages::insert(
        &mut store,
        &NewMessage {
            task_id: None,
            root_id: "fixture",
            from: "human",
            to: "external:claude-code",
            kind: "message",
            body: "Please review the result",
            reply_to: None,
            request_id: None,
            held: false,
        },
        42.0,
    )
    .unwrap();
    let prompt = sb.hook(
        &["msg", "hook", "prompt", "--planner", "claude-code"],
        payload,
    );
    assert!(
        prompt.stdout.contains("Please review the result"),
        "{} {}",
        prompt.stdout,
        prompt.stderr
    );
    for _ in 0..2 {
        let out = sb.hook(
            &["msg", "hook", "stop", "--planner", "claude-code"],
            payload,
        );
        assert_eq!(
            serde_json::from_str::<Value>(&out.stdout).unwrap()["decision"],
            "block"
        );
    }
    assert_eq!(
        sb.hook(
            &["msg", "hook", "stop", "--planner", "claude-code"],
            payload
        )
        .stdout,
        ""
    );
    messages::mark_read(
        &mut store,
        "external:claude-code",
        &[m["id"].as_str().unwrap()],
        43.0,
    )
    .unwrap();
    assert_eq!(
        sb.hook(
            &["msg", "hook", "prompt", "--planner", "claude-code"],
            payload
        )
        .stdout,
        ""
    );
}

#[test]
fn activity_worker_rebuilds_profile_and_releases_only_its_lock() {
    let mut sb = setup();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 60.0;
    let logs = sb.home().join(".claude/projects/fixture");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("session.jsonl"),
        format!("{}\n", json!({"timestamp":at.to_string()})),
    )
    .unwrap();
    let lock = sb.pacer_home().join("activity.lock");
    fs::write(
        &lock,
        json!({"at":at,"pid":1,"token":"fixture"}).to_string(),
    )
    .unwrap();
    sb.set_env("PACER_ACTIVITY_LOCK_TOKEN", "fixture");
    let out = sb.cli(&["_activity"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "");
    let profile: Value =
        serde_json::from_slice(&fs::read(sb.pacer_home().join("activity.json")).unwrap()).unwrap();
    assert_eq!(profile["days"], 1);
    assert_eq!(profile["bins"].as_array().unwrap().len(), 168);
    assert!(!lock.exists());
    fs::write(&lock, r#"{"token":"another-worker"}"#).unwrap();
    assert_eq!(sb.cli(&["_activity"]).code, 0);
    assert!(lock.exists());
}

#[test]
#[cfg(feature = "test-seams")]
fn history_worker_recovers_after_crash_without_duplicate_usage() {
    use pacer_store::TaskStore;
    let mut sb = setup();
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    for i in 0..3 {
        let id = format!("t-20261214-120000-{i:04x}");
        let log = sb.pacer_home().join(format!("history-{i}.log"));
        fs::write(&log, "tokens used\n1,234\n--- exit 0\n").unwrap();
        store.insert(&json!({"id":id,"state":"done","rev":1,"createdAt":1800000000,"settledAt":1800000030,"brief":{"goal":"fixture","repo":sb.repo()},"attempts":[{"executor":"codex","startedAt":1800000000,"endedAt":1800000030,"log":log}]}), 1800000030.0).unwrap();
    }
    sb.set_env("PACER_TEST_HISTORY_CRASH_AFTER", "1");
    assert_eq!(sb.cli(&["_task-history"]).code, 86);
    sb.unset_env("PACER_TEST_HISTORY_CRASH_AFTER");
    let out = sb.cli(&["_task-history"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = sb.cli(&["_task-history"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let db = store.connection().unwrap();
    assert_eq!(
        db.query_row::<i64, _, _>("SELECT count(*) FROM attempt_usage", [], |r| r.get(0))
            .unwrap(),
        3
    );
    assert_eq!(
        db.query_row::<i64, _, _>("SELECT sum(total) FROM attempt_usage", [], |r| r.get(0))
            .unwrap(),
        3702
    );
    assert_eq!(
        db.query_row::<i64, _, _>("SELECT count(*) FROM task_first_settle", [], |r| r.get(0))
            .unwrap(),
        3
    );
}

#[test]
fn planner_guard_enforces_each_mode_and_logs_verdicts() {
    #[allow(unused_mut)] // Timing injection exists only with test-seams.
    let mut sb = setup();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let codex = sb.home().join(".codex/sessions/fixture");
    fs::create_dir_all(&codex).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::write(codex.join("rollout-fixture.jsonl"), format!("{}\n", json!({"timestamp":now.to_string(),"payload":{"rate_limits":{"primary":{"used_percent":10,"window_minutes":10080,"resets_at":now+259200.0}}}}))).unwrap();
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    sb.hook(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage":80,"resets_at":now+259200.0}}})
            .to_string(),
    );
    fs::create_dir_all(sb.pacer_home().join("state")).unwrap();
    #[cfg(feature = "test-seams")]
    {
        use std::time::Duration;
        fs::write(
            sb.pacer_home().join("state/mode-hold.json"),
            json!({"mode":"strict","until":now+600.0}).to_string(),
        )
        .unwrap();
        sb.set_env("PACER_TEST_HOOK_STATUS_DELAY_MS", "800");
        let out = sb.hook_with_deadline(&["guard", "--planner", "claude-code"], r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose","prompt":"implement"}}"#, Duration::from_millis(900), Duration::from_secs(4));
        assert!(
            out.stdout.contains("permissionDecision\":\"deny"),
            "{}",
            out.stdout
        );
        let late = sb.hook_with_deadline(
            &["guard", "--planner", "claude-code"],
            r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose"}}"#,
            Duration::from_millis(1100),
            Duration::from_secs(4),
        );
        assert_eq!(late.stdout, "");
        sb.set_env("PACER_TEST_HOOK_STATUS_DELAY_MS", "10050");
        let timed_out = sb.hook_with_deadline(
            &["guard", "--planner", "claude-code"],
            r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose"}}"#,
            Duration::ZERO,
            Duration::from_secs(12),
        );
        assert_eq!(
            (
                timed_out.code,
                timed_out.stdout.as_str(),
                timed_out.stderr.as_str()
            ),
            (0, "", "")
        );
        sb.set_env("PACER_TEST_HOOK_STATUS_DELAY_MS", "1600");
        let out = sb.hook_with_deadline(
            &["session-start", "--planner", "claude-code"],
            "{}",
            Duration::ZERO,
            Duration::from_secs(4),
        );
        assert!(out.stdout.contains("# pacer delegation policy"));
        assert!(out.stdout.contains("Subscription budget status"));
        sb.unset_env("PACER_TEST_HOOK_STATUS_DELAY_MS");
    }
    for mode in ["strict", "normal", "emergency", "relaxed"] {
        fs::write(
            sb.pacer_home().join("state/mode-hold.json"),
            json!({"mode":mode,"until":now+600.0}).to_string(),
        )
        .unwrap();
        let out = sb.hook(&["guard", "--planner", "claude-code"], r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose","prompt":"implement the feature"}}"#);
        assert_eq!(out.code, 0);
        assert_eq!(out.stderr, "");
        assert_eq!(
            out.stdout.contains("permissionDecision\":\"deny"),
            mode != "relaxed",
            "{mode}: {}",
            out.stdout
        );
        // Cursor's JSON object predicate must run before defaults are extracted.
        fs::write(sb.pacer_home().join("strategy.yaml"), "planner: cursor\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n").unwrap();
        for input in ["null", "42", "\"text\"", "[]"] {
            assert_eq!(
                sb.hook(&["guard", "--planner", "cursor"], input).stdout,
                "{\"permission\":\"allow\"}\n"
            );
        }
        fs::write(sb.pacer_home().join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n").unwrap();
        let surrogate = sb.hook(&["guard", "--planner", "claude-code"], r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose","prompt":"\ud800"},"extra":1e400}"#);
        assert_eq!(
            surrogate.stdout.contains("permissionDecision\":\"deny"),
            mode != "relaxed",
            "{mode}: {}",
            surrogate.stdout
        );
        let reviewer = sb.hook(
            &["guard", "--planner", "claude-code"],
            r#"{"tool_name":"Agent","tool_input":{"subagent_type":"security-reviewer"}}"#,
        );
        assert_eq!(reviewer.stdout, "");
    }
    let labels = fs::read_to_string(sb.pacer_home().join("labels.jsonl")).unwrap();
    assert!(labels.contains("\"blocked\":true"), "{labels}");
}

#[test]
fn fifo_ledger_file_and_fault_log_cannot_hold_the_hook_process() {
    use std::time::Duration;
    let sb = setup();
    fs::create_dir_all(sb.pacer_home().join("logs")).unwrap();
    // The ledger file of the default folder's owner, as a pipe nobody writes to.
    let seed = sb.hook(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage": 5}}}).to_string(),
    );
    assert_eq!(seed.code, 0);
    let id = claude_ledger(&sb)[0]["owner"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ledger = format!("usage/claude/{id}.json");
    fs::remove_file(sb.pacer_home().join(&ledger)).unwrap();
    for path in [ledger.as_str(), "logs/hooks.log"] {
        nix::unistd::mkfifo(
            &sb.pacer_home().join(path),
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
    }
    let out = sb.hook_with_deadline(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage": 6}}}).to_string(),
        Duration::ZERO,
        Duration::from_secs(3),
    );
    assert_eq!(
        (out.code, out.stdout.as_str(), out.stderr.as_str()),
        (0, "", "")
    );
}

#[test]
fn malformed_hook_forms_have_typescript_usage_errors() {
    let sb = setup();
    for args in [
        vec!["msg", "hook"],
        vec!["msg", "hook", "unknown", "--planner", "codex"],
        vec!["msg", "hook", "prompt", "--planner", "cursor"],
    ] {
        let out = sb.hook(&args, "{}");
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.trim()),
            (
                2,
                "",
                "usage: pacer msg hook session|stop|prompt --planner <claude-code|codex>"
            )
        );
    }
    for args in [
        vec!["status", "--hook"],
        vec!["status", "--hook", "unknown"],
    ] {
        let out = sb.hook(&args, "{}");
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.trim()),
            (
                2,
                "",
                "pacer status: --hook needs a planner: claude-code, codex, cursor, opencode"
            )
        );
    }
}

// The Rust status line files Claude Code's readings in the usage ledger as the TypeScript one does
// (ADR 0035); the TypeScript oracle then renders the same line from the same ledger.
#[test]
fn healthy_statusline_dispatch_matches_the_full_typescript_oracle() {
    let bun = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("bun"))
        .find(|p| p.is_file())
        .unwrap();
    let mut sb = setup();
    let strategy = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  work: {kind: claude, home: ~/work-claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cli/src/commands/hooks/tests/oracle.ts");
    for (folder, percent) in [
        (None, 37),
        (Some("work-claude"), 81),
        (Some("unknown"), 100),
    ] {
        sb.unset_env("CLAUDE_CONFIG_DIR");
        if let Some(folder) = folder {
            sb.set_env(
                "CLAUDE_CONFIG_DIR",
                sb.home().join(folder).to_str().unwrap(),
            );
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let out = sb.hook(&["statusline"], &json!({"rate_limits":{"seven_day":{"used_percentage":percent,"resets_at":now+259200.0}}}).to_string());
        // The capture just filed is the newest in the ledger; the oracle reads at that moment.
        let captured = claude_ledger(&sb)[0]["capturedAt"].clone();
        sb.set_env(
            "HOOK_ORACLE_INPUT",
            &json!({"op":"statusline","now":captured}).to_string(),
        );
        let ts = sb.run_on_path(bun.to_str().unwrap(), &[script.to_str().unwrap()]);
        assert_eq!(ts.code, 0, "{}", ts.stderr);
        assert_eq!(out.code, 0);
        assert!(!out.stdout.trim().is_empty());
        assert_eq!(out.stdout, ts.stdout, "{folder:?}");
    }
}

#[test]
#[cfg(feature = "test-seams")]
fn stale_activity_rebuild_survives_hook_exit_and_is_single_flight() {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let mut sb = setup();
    sb.set_env("PACER_PORT", "1");
    // Build/locate the binary before measuring the hook lifetime.
    assert_eq!(
        sb.hook(&["session-start", "--planner", "claude-code"], "{}")
            .code,
        0
    );
    let started = sb.pacer_home().join("activity-started");
    sb.set_env("PACER_TEST_ACTIVITY_STARTED", started.to_str().unwrap());
    let lock = sb.pacer_home().join("activity.lock");
    // Even a failing assertion must stop only the worker this fixture started.
    struct WorkerCleanup(std::path::PathBuf, std::path::PathBuf);
    impl Drop for WorkerCleanup {
        fn drop(&mut self) {
            if self.1.exists() {
                for pid in fs::read_to_string(&self.0).unwrap_or_default().lines() {
                    if let Ok(pid) = pid.parse::<i32>() {
                        let _ = nix::sys::signal::kill(
                            nix::unistd::Pid::from_raw(pid),
                            nix::sys::signal::Signal::SIGTERM,
                        );
                    }
                }
            }
        }
    }
    let _cleanup = WorkerCleanup(started.clone(), lock.clone());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let old = json!({"builtAt":now-172800.0,"bins":vec![0;168],"active":[],"days":0});
    let profile = sb.pacer_home().join("activity.json");
    fs::write(&profile, old.to_string()).unwrap();
    let logs = sb.home().join(".claude/projects/fixture");
    fs::create_dir_all(&logs).unwrap();
    let mut log = fs::File::create(logs.join("session.jsonl")).unwrap();
    let row = format!(
        "{}\n",
        json!({"timestamp":now.to_string(),"padding":"x".repeat(512)})
    );
    // A real rescan, plus the worker-only seam, deterministically outlasts the hook.
    for _ in 0..100000 {
        log.write_all(row.as_bytes()).unwrap();
    }
    drop(log);
    let before = Instant::now();
    let first = sb.hook(&["session-start", "--planner", "claude-code"], "{}");
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert!(first.stdout.contains("Subscription budget status"));
    assert!(before.elapsed() < Duration::from_secs(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&profile).unwrap()).unwrap(),
        old
    );
    let owned = fs::read(&lock).unwrap();
    let second = sb.hook(&["status", "--hook", "claude-code"], "{}");
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(fs::read(&lock).unwrap(), owned);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&profile).unwrap()).unwrap(),
        old
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while lock.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!lock.exists(), "detached rebuild did not release its lock");
    let fresh: Value = serde_json::from_slice(&fs::read(&profile).unwrap()).unwrap();
    assert!(fresh["builtAt"].as_f64().unwrap() >= now);
    assert_eq!(fresh["days"], 1);
    assert!(started.exists());
    assert_eq!(fs::read_to_string(&started).unwrap().lines().count(), 1);
    assert!(
        !sb.marker_present(),
        "native rebuild must not start Bun/core"
    );
}

#[test]
#[cfg(feature = "test-seams")]
fn activity_worker_failures_release_owned_lock_and_allow_the_next_hook() {
    use std::time::{Duration, Instant};
    for failure in [
        "runtime-error",
        "panic-init",
        "rebuild-error",
        "panic-rebuild",
    ] {
        let mut sb = setup();
        sb.set_env("PACER_TEST_ACTIVITY_FAILURE", failure);
        sb.set_env("PACER_ACTIVITY_LOCK_TOKEN", "fixture-token");
        let lock = sb.pacer_home().join("activity.lock");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        fs::write(
            &lock,
            json!({"at":now,"pid":0,"token":"fixture-token"}).to_string(),
        )
        .unwrap();
        let out = sb.hook(&["_activity"], "");
        assert_ne!(out.code, 0, "{failure}: {out:?}");
        assert!(out.stderr.contains("injected activity"), "{out:?}");
        // Check immediately after exit: no age-based recovery or polling.
        assert!(!lock.exists(), "{failure}: lock survived worker exit");

        // A hook must actually spawn a replacement worker immediately, without
        // waiting 600 seconds. Its inherited token supersedes the fixture token.
        let started = sb.pacer_home().join("activity-started");
        sb.set_env("PACER_TEST_ACTIVITY_STARTED", started.to_str().unwrap());
        fs::write(
            sb.pacer_home().join("activity.json"),
            json!({
                "builtAt":now-172800.0,"bins":vec![0;168],"active":[],"days":0
            })
            .to_string(),
        )
        .unwrap();
        struct Cleanup(std::path::PathBuf, std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if self.1.exists() {
                    for pid in fs::read_to_string(&self.0).unwrap_or_default().lines() {
                        if let Ok(pid) = pid.parse::<i32>() {
                            let _ = nix::sys::signal::kill(
                                nix::unistd::Pid::from_raw(pid),
                                nix::sys::signal::Signal::SIGTERM,
                            );
                        }
                    }
                }
            }
        }
        let _cleanup = Cleanup(started.clone(), lock.clone());
        let next = sb.hook(&["session-start", "--planner", "claude-code"], "{}");
        assert_eq!(next.code, 0, "{next:?}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while (!started.exists() || lock.exists()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            fs::read_to_string(started).unwrap().lines().count(),
            1,
            "{failure}"
        );
        assert!(
            !lock.exists(),
            "{failure}: replacement worker lock survived"
        );
        assert!(!sb.marker_present());
    }
}

#[test]
#[cfg(feature = "test-seams")]
fn activity_worker_failure_preserves_another_token() {
    for failure in [
        "runtime-error",
        "panic-init",
        "rebuild-error",
        "panic-rebuild",
    ] {
        let mut sb = setup();
        sb.set_env("PACER_TEST_ACTIVITY_FAILURE", failure);
        sb.set_env("PACER_ACTIVITY_LOCK_TOKEN", "old-worker");
        let lock = sb.pacer_home().join("activity.lock");
        let bytes = json!({"at":1,"pid":0,"token":"replacement-worker"}).to_string();
        fs::write(&lock, &bytes).unwrap();
        assert_ne!(sb.hook(&["_activity"], "").code, 0);
        assert_eq!(fs::read_to_string(lock).unwrap(), bytes, "{failure}");
    }
}
