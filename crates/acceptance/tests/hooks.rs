#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::fs;

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n").unwrap();
    sb
}

#[test]
fn corrupt_status_cache_is_silent_and_capture_is_atomic() {
    let sb = setup();
    fs::create_dir_all(sb.pacer_home().join("cache")).unwrap();
    fs::write(
        sb.pacer_home().join("cache/claude-rate-limits.json"),
        "{bad",
    )
    .unwrap();
    let corrupt = sb.hook(&["statusline"], "{}");
    assert_eq!(
        (
            corrupt.code,
            corrupt.stdout.as_str(),
            corrupt.stderr.as_str()
        ),
        (0, "", "")
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), "{bad").unwrap();
    let out = sb.hook(&["statusline"], "{bad");
    assert_eq!(
        (out.code, out.stdout.as_str(), out.stderr.as_str()),
        (0, "", "")
    );
    let out = sb.hook(
        &["statusline"],
        &json!({"rate_limits":{"seven_day":{"used_percentage": 23}}}).to_string(),
    );
    assert_eq!(out.code, 0);
    assert_eq!(out.stdout, "");
    let cache: Value = serde_json::from_slice(
        &fs::read(sb.pacer_home().join("cache/claude-rate-limits.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cache["seven_day"]["used_percentage"], 23);
    assert!(cache["captured_at"].as_f64().unwrap() > 0.0);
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
    let sb = setup();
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
