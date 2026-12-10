//! S1.5 scenarios S1-S3, S5, S7, S8: usage, status and pace, answered natively with the core
//! off. The built-in readers read fixtures under the sandbox `HOME`; nothing here reaches a core.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    // The login PATH stub: `codex` is installed.
    sb.stub("codex", Recipe::Ok);
    sb
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn rollout(sb: &Sandbox, used: f64) {
    let at = now() - 60.0;
    let line = json!({"timestamp": at.to_string(), "payload": {"rate_limits": {
        "primary": {"used_percent": used, "window_minutes": 10080, "resets_at": at + 3.0 * 86400.0}}}});
    write(
        &sb.home().join(".codex/sessions/2026/01/01/rollout-a.jsonl"),
        &format!("{line}\n"),
    );
}

fn result(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn provider<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["providers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .unwrap_or_else(|| panic!("no provider {id}: {status}"))
}

/// S1: a Codex rollout fixture at 50 % weekly gives its verdict, and `installed` is true.
#[test]
fn s1_a_codex_rollout_at_half_the_weekly_window_gets_a_verdict() {
    let sb = setup();
    rollout(&sb, 50.0);
    let service = sb.serve();
    let status = result(&sb, &service, "routing.status", json!({}));
    let codex = provider(&status, "codex");
    assert_eq!(codex["installed"], true, "{codex}");
    assert_eq!(
        codex["windows"][0]["usedPct"].as_f64(),
        Some(50.0),
        "{codex}"
    );
    assert_eq!(codex["windows"][0]["name"], "weekly", "{codex}");
    assert!(
        ["AHEAD", "BEHIND", "ON_PACE", "EXPIRING", "OK"]
            .contains(&codex["verdict"].as_str().unwrap_or("")),
        "{codex}"
    );
    assert!(codex.get("error").is_none(), "{codex}");
}

/// S2: a future `exhausted.json` mark makes the account EXHAUSTED and excludes the runner.
#[test]
fn s2_a_future_exhausted_mark_excludes_the_runner() {
    let sb = setup();
    rollout(&sb, 10.0);
    // What `limits.report` leaves: the mark and its evidence record.
    let until = now() + 3600.0;
    write(
        &sb.pacer_home().join("exhausted.json"),
        &json!({"codex": until}).to_string(),
    );
    write(
        &sb.pacer_home().join("state/exhausted-evidence.json"),
        &json!({"codex": {"observedAt": now(), "until": until, "manual": true}}).to_string(),
    );
    let service = sb.serve();
    let status = result(&sb, &service, "routing.status", json!({}));
    let text = status.to_string();
    assert!(text.contains("EXHAUSTED"), "{status}");
    let excluded = status["executors"]["excluded"].to_string();
    assert!(
        excluded.contains("codex") && excluded.to_lowercase().contains("exhausted"),
        "{excluded}"
    );
}

/// S3: ten days of activity logs: the profile is built (`calendarPace` false, `activity.json`
/// written by the status loop).
#[test]
fn s3_ten_days_of_activity_build_a_profile() {
    let sb = setup();
    rollout(&sb, 10.0);
    let start = now() - 10.0 * 86400.0;
    let lines: String = (0..240)
        .map(|hour| {
            format!(
                "{}\n",
                json!({"timestamp": (start + f64::from(hour) * 3600.0).to_string(), "type": "x"})
            )
        })
        .collect();
    write(&sb.home().join(".claude/projects/p/session.jsonl"), &lines);
    let service = sb.serve();
    let activity = sb.pacer_home().join("activity.json");
    assert!(
        sb.wait_until(Duration::from_secs(60), || activity.exists()),
        "activity.json was not written"
    );
    let ok = sb.wait_until(Duration::from_secs(60), || {
        let reply = sb.http(&service, "routing.status", json!({}));
        reply.status == 200 && reply.json()["result"]["calendarPace"] == false
    });
    assert!(ok, "calendarPace stayed true");
}

/// S5: `delegation.pause 1h` shows as `paused.until` in status.
#[test]
fn s5_a_pause_shows_in_status() {
    let sb = setup();
    let service = sb.serve();
    let paused = result(&sb, &service, "delegation.pause", json!({"for": "1h"}));
    let until = paused["until"].as_f64().unwrap();
    assert!((until - now() - 3600.0).abs() < 30.0, "{paused}");
    let status = result(&sb, &service, "routing.status", json!({}));
    assert_eq!(status["paused"]["until"].as_f64(), Some(until), "{status}");
    result(&sb, &service, "delegation.resume", json!({}));
    let status = result(&sb, &service, "routing.status", json!({}));
    assert!(status["paused"].is_null(), "{status}");
}

/// S7 (status half): a corrupt `pause.json` keeps launches held and warns.
#[test]
fn s7_a_corrupt_pause_file_holds_and_warns() {
    let sb = setup();
    write(&sb.pacer_home().join("state/pause.json"), "{not json");
    let service = sb.serve();
    let status = result(&sb, &service, "routing.status", json!({}));
    assert!(status["paused"].is_object(), "{status}");
    assert!(
        status["warnings"].to_string().contains("pause.json"),
        "{status}"
    );
}

/// S8: `mode.hold` with 20 concurrent `snapshot.get`: every reply is JSON, none a 500.
#[test]
fn s8_mode_hold_with_concurrent_snapshots_answers_json() {
    let mut sb = setup();
    // `snapshot.get` still asks the core for the probes other slices own (tasks, setup, machine);
    // core-off it answers `unavailable`, which is JSON. Only the status part is S1.5's.
    sb.allow_core_reach("snapshot (core parts)");
    let service = sb.serve();
    let sb = &sb;
    let service = &service;
    std::thread::scope(|scope| {
        let hold = scope.spawn(move || sb.http(service, "mode.hold", json!({"mode": "strict"})));
        let reads: Vec<_> = (0..20)
            .map(|_| scope.spawn(move || sb.http(service, "snapshot.get", json!({}))))
            .collect();
        let held = hold.join().unwrap();
        assert_eq!(held.status, 200, "{}", held.body);
        for read in reads {
            let reply = read.join().unwrap();
            assert_ne!(reply.status, 500, "{}", reply.body);
            assert!(
                serde_json::from_str::<Value>(&reply.body).is_ok(),
                "not JSON: {}",
                reply.body
            );
        }
    });
}

/// Cold start, then `limits.check`: a missing link never leaves a poisoned reading (B1).
#[test]
fn b1_limits_check_right_after_a_cold_start_has_no_link_error() {
    let sb = setup();
    rollout(&sb, 30.0);
    let service = sb.serve();
    let checked = result(&sb, &service, "limits.check", json!({}));
    assert!(!checked.to_string().contains("not ready"), "{checked}");
}

/// A standby serve (a second one on the same home, which runs no loops) answers real status
/// rather than "status is warming up".
#[test]
fn s9_a_standby_serve_answers_real_status() {
    let sb = setup();
    rollout(&sb, 50.0);
    let first = sb.serve();
    let standby = sb.serve();
    assert_ne!(first.port, standby.port);
    let status = result(&sb, &standby, "routing.status", json!({}));
    assert_eq!(provider(&status, "codex")["installed"], true, "{status}");
}
