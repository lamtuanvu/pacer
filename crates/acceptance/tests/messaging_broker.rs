#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S5.7 black-box broker scenarios. Services and stub process groups are owned by sandbox drop guards.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_store::{TaskStore, messages};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};
const WAIT: Duration = Duration::from_secs(90);
const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
fn setup() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_TEST_BROKER_INTERVAL_MS", "100");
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

fn claude(sb: &Sandbox, scenario: &Scenario) -> PathBuf {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("claude-starts").join("starts.log");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) echo \"start $*\" >> '{}'; PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            starts.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    starts
}

fn plain() -> Scenario {
    Scenario {
        turns: vec![
            vec![Act::text("first"), Act::ok("first result")],
            vec![Act::text("second"), Act::ok("second result")],
        ],
        ..Scenario::default()
    }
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

fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn attempts(t: &Value) -> usize {
    t["attempts"].as_array().map_or(0, Vec::len)
}

fn settled_after(sb: &Sandbox, id: &str, n: usize) -> Value {
    let done = |t: &Value| {
        matches!(
            t["state"].as_str(),
            Some("done" | "partial" | "failed" | "limit" | "stopped")
        ) && t["run"].is_null()
            && attempts(t) >= n
            // The run-end hook runs after the outcome commits; it ends the turn.
            && t["pendingTurn"].is_null()
    };
    assert!(
        sb.wait_until(WAIT, || done(&stored(sb, id))),
        "never settled: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
}

fn running(sb: &Sandbox, id: &str) -> Value {
    let live = |t: &Value| t["state"] == "running" && t["run"]["pid"].is_number();
    assert!(
        sb.wait_until(WAIT, || live(&stored(sb, id))),
        "never running: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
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

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn health(sb: &Sandbox, service: &Service) -> Value {
    sb.http_raw(service, "GET", "/health").json()["runtime"].clone()
}
fn live_row(sb: &Sandbox, node: &str) -> Value {
    let mut db = TaskStore::open(sb.pacer_home()).unwrap();
    db.connection().unwrap().query_row("SELECT reason,nudges,next_at,escalated_at FROM msg_liveness WHERE node=?",[node],|r|Ok(json!({"reason":r.get::<_,String>(0)?,"nudges":r.get::<_,i64>(1)?,"nextAt":r.get::<_,f64>(2)?,"escalatedAt":r.get::<_,Option<f64>>(3)?}))).unwrap_or(Value::Null)
}
fn nudges(sb: &Sandbox, id: &str) -> usize {
    messages::thread(
        &mut TaskStore::open(sb.pacer_home()).unwrap(),
        id,
        None,
        None,
    )
    .unwrap()
    .iter()
    .filter(|m| m["kind"] == "nudge")
    .count()
}
fn stalled(sb: &Sandbox, service: &Service) -> String {
    claude(
        sb,
        &Scenario {
            turns: vec![vec![Act::text("working"), Act::WaitInterrupt]],
            ..Default::default()
        },
    );
    let id = delegate(sb, service, "broker liveness fixture");
    running(sb, &id);
    let now = pacer_foundation::ctx::unix_now();
    fs::write(
        sb.pacer_home().join(".test-broker-progress.json"),
        json!({&id:{"phase":"working","gitObserved":true,"lastChangeAt":now-4000.0}}).to_string(),
    )
    .unwrap();
    fs::write(sb.pacer_home().join(".test-clock-offset-s"), "4000").unwrap();
    id
}
#[test]
fn b1_one_nudge_then_no_second_inside_backoff() {
    let sb = setup();
    let service = sb.serve();
    let id = stalled(&sb, &service);
    let node = format!("task:{id}");
    assert!(
        sb.wait_until(WAIT, || live_row(&sb, &node)["reason"] == "no_progress"),
        "{}",
        service_logs(&sb)
    );
    fs::write(sb.pacer_home().join(".test-clock-offset-s"), "4061").unwrap();
    assert!(
        sb.wait_until(WAIT, || nudges(&sb, &id) == 1),
        "{}",
        live_row(&sb, &node)
    );
    let before = health(&sb, &service)["loops"]["msg-broker"]["ticks"]
        .as_u64()
        .unwrap();
    assert!(sb.wait_until(WAIT, || {
        health(&sb, &service)["loops"]["msg-broker"]["ticks"]
            .as_u64()
            .unwrap_or(0)
            > before + 2
    }));
    assert_eq!(nudges(&sb, &id), 1);
    assert_eq!(live_row(&sb, &node)["nudges"], 1);
    quiet(&sb);
}
#[test]
fn b2_exhausted_account_escalates_without_nudge() {
    let sb = setup();
    let service = sb.serve();
    let id = stalled(&sb, &service);
    let until = pacer_foundation::ctx::unix_now() + 86400.0;
    fs::write(
        sb.pacer_home().join("exhausted.json"),
        json!({"claude":until}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(sb.pacer_home().join("state")).unwrap();
    fs::write(
        sb.pacer_home().join("state/exhausted-evidence.json"),
        json!({"claude":{"manual":true,"observedAt":pacer_foundation::ctx::unix_now(),"until":until}}).to_string(),
    )
    .unwrap();
    fs::write(sb.pacer_home().join(".test-clock-offset-s"), "4061").unwrap();
    assert!(sb.wait_until(WAIT, || {
        live_row(&sb, &format!("task:{id}"))["escalatedAt"].is_number()
    }));
    assert_eq!(nudges(&sb, &id), 0);
    quiet(&sb);
}
#[test]
fn b3_slow_tick_stays_single_flight() {
    let sb = setup();
    let service = sb.serve();
    fs::write(sb.pacer_home().join(".test-broker-slow-ms"), "2500").unwrap();
    assert!(sb.wait_until(WAIT, || {
        !sb.pacer_home().join(".test-broker-slow-ms").exists()
    }));
    let before = health(&sb, &service)["loops"]["msg-broker"]["ticks"].clone();
    // The injected tick is still sleeping across several 100 ms scheduler intervals.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        health(&sb, &service)["loops"]["msg-broker"]["ticks"],
        before
    );
    assert!(sb.wait_until(WAIT, || {
        health(&sb, &service)["loops"]["msg-broker"]["ticks"]
            .as_u64()
            .unwrap_or(0)
            >= 2
    }));
    quiet(&sb);
}
#[test]
fn b4_panicking_tick_restarts_and_other_loops_continue() {
    let sb = setup();
    fs::write(sb.pacer_home().join(".test-broker-panic"), "").unwrap();
    let service = sb.serve();
    assert!(sb.wait_until(WAIT, || {
        let h = health(&sb, &service);
        h["loops"]["msg-broker"]["restarts"] == 1 && h["loops"]["msg-broker"]["state"] == "ok"
    }));
    assert_eq!(sb.http(&service, "version.get", json!({})).status, 200);
    assert!(
        health(&sb, &service)["loops"]["jobs"]["ticks"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    quiet(&sb);
}
#[test]
fn b5_fourth_stop_releases_same_pending_set_and_escalates() {
    let sb = setup();
    let strategy = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap()
        + "messaging:\n  hooks: {stop: block, stop_release_after: 3}\n";
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let _service = sb.serve();
    let mut db = TaskStore::open(sb.pacer_home()).unwrap();
    messages::insert(
        &mut db,
        &messages::NewMessage {
            task_id: None,
            root_id: "external:codex",
            from: "human",
            to: "external:codex",
            kind: "message",
            body: "decide",
            reply_to: None,
            request_id: None,
            held: false,
        },
        pacer_foundation::ctx::unix_now(),
    )
    .unwrap();
    for _ in 0..3 {
        let out = sb.cli(&["msg", "hook", "stop", "--planner", "codex"]);
        assert!(out.code == 0, "{}", out.stderr);
        assert_eq!(
            serde_json::from_str::<Value>(&out.stdout).unwrap()["decision"],
            "block"
        );
    }
    let out = sb.cli(&["msg", "hook", "stop", "--planner", "codex"]);
    assert!(out.stdout.trim().is_empty(), "{}", out.stdout);
    assert!(live_row(&sb, "external:codex")["escalatedAt"].is_number());
    quiet(&sb);
}
#[test]
fn b6_next_tick_delivers_pending_message_on_settled_task() {
    let sb = setup();
    claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "settled pending fixture");
    settled_after(&sb, &id, 1);
    let mut db = TaskStore::open(sb.pacer_home()).unwrap();
    let node = format!("task:{id}");
    let root = messages::root_of(&mut db, &node).unwrap();
    let (m, _) = messages::insert(
        &mut db,
        &messages::NewMessage {
            task_id: Some(&id),
            root_id: &root,
            from: "human",
            to: &node,
            kind: "message",
            body: "message missed by send",
            reply_to: None,
            request_id: Some("missed-delivery"),
            held: false,
        },
        pacer_foundation::ctx::unix_now(),
    )
    .unwrap();
    settled_after(&sb, &id, 2);
    assert_eq!(
        messages::get(&mut db, m["id"].as_str().unwrap())
            .unwrap()
            .unwrap()["status"],
        "delivered"
    );
    quiet(&sb);
}
