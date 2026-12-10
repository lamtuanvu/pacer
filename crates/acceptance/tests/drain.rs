#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! S1.9a scenarios: the queue drain and the reservation (Q1 to Q4, R4, R5, R10, D8's run part),
//! with the core off. A task delegated over stdio is queued; the service's `drain` loop routes
//! and reserves it, and the `test-seams` launcher records the launch instead of starting an
//! attempt (the attempt runner is S1.9b). Every sandbox puts recording `launchctl` and
//! `systemctl` stubs first on `PATH`, with a temporary `HOME` and `PACER_HOME`.
//!
//! Not covered black-box: priority order (a plain delegate has no work node; unit-tested in
//! `pacer-runner`), R6 (needs a step task with `needs`; unit-tested) and P5 (needs S1.13/S1.15
//! for 10 concurrent delegates over both doors).
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const TWO: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  grok: {kind: grok, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\n  grok: {}\nrouting:\n  - default: [codex, grok]\n";
const ONE_MACHINE_SLOT: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {max_tasks: 4}\nrouting:\n  - default: [codex]\nexecution:\n  local_max_tasks: 1\n";
const WAIT: Duration = Duration::from_secs(60);

fn setup(strategy: &str) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-record"), "").unwrap();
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
    for agent in ["claude", "codex"] {
        sb.stub(agent, Recipe::Ok);
    }
    // A signed-in Grok Build CLI, as the identity probe reads it.
    sb.stub_script(
        "grok",
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'grok 1.0.0' ;;\n  --help) printf 'Commands:\\n  whoami   Show the account\\n' ;;\n  whoami) echo '{\"isAuthenticated\":true,\"status\":\"authenticated\"}' ;;\nesac\nexit 0\n",
    );
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    sb
}

fn no_service_manager_call(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(
        !log.exists(),
        "a service manager was reached: {}",
        fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn delegate(sb: &Sandbox, service: &Service, goal: &str, extra: Value) -> String {
    let mut params = json!({"goal": goal, "repo": sb.repo().display().to_string(),
        "difficulty": "simple", "force": true});
    if let (Some(base), Some(add)) = (params.as_object_mut(), extra.as_object()) {
        base.extend(add.clone());
    }
    let reply = sb.http(service, "task.delegate", params);
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn task(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let reply = sb.http(service, "task.get", json!({"id": id}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"].clone()
}

fn launches(sb: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sb.pacer_home().join(".test-launches.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn launched(sb: &Sandbox, id: &str) -> bool {
    launches(sb).iter().any(|l| l["id"] == id)
}

fn machine(sb: &Sandbox, value: Value) {
    fs::write(
        sb.pacer_home().join(".test-machine.json"),
        value.to_string(),
    )
    .unwrap();
}

#[test]
fn a_delegated_task_is_routed_reserved_and_launched() {
    let sb = setup(TWO);
    let service = sb.serve();
    let id = delegate(&sb, &service, "write the changelog", json!({}));
    assert!(sb.wait_until(WAIT, || launched(&sb, &id)), "never launched");
    let t = task(&sb, &service, &id);
    assert_eq!(t["state"], "running", "{t}");
    assert_eq!(t["executor"], "codex", "{t}");
    assert!(t["queue"].is_null(), "{t}");
    // Write-ahead step 1: the run directory is for attempt 1.
    let record = launches(&sb).into_iter().find(|l| l["id"] == id).unwrap();
    assert!(
        record["dir"].as_str().is_some_and(|d| d.ends_with("/1")),
        "{record}"
    );
    assert!(record["lease"].as_str().is_some_and(|l| !l.is_empty()));
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn q1_three_queued_launch_in_age_order_and_positions_match() {
    // One slot in all: the oldest starts, the others wait in launch order.
    let sb = setup(ONE_MACHINE_SLOT);
    let service = sb.serve();
    machine(&sb, json!({"pressure": 4}));
    let first = delegate(&sb, &service, "first job", json!({}));
    let second = delegate(&sb, &service, "second job", json!({}));
    let third = delegate(&sb, &service, "third job", json!({}));
    assert!(sb.wait_until(WAIT, || {
        [&first, &second, &third]
            .iter()
            .all(|id| task(&sb, &service, id)["queue"]["position"].is_number())
    }));
    let positions: Vec<_> = [&first, &second, &third]
        .iter()
        .map(|id| task(&sb, &service, id)["queue"]["position"].clone())
        .collect();
    assert_eq!(positions, [json!(1), json!(2), json!(3)]);
    machine(&sb, json!({"pressure": 1}));
    assert!(sb.wait_until(WAIT, || launched(&sb, &first)));
    // `local_max_tasks: 1`: the others still wait, now at positions 1 and 2.
    assert!(sb.wait_until(WAIT, || {
        task(&sb, &service, &second)["queue"]["position"] == 1
            && task(&sb, &service, &third)["queue"]["position"] == 2
    }));
    assert!(!launched(&sb, &second) && !launched(&sb, &third));
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn r4_the_machine_cap_queues_the_second_task_as_no_slot() {
    let sb = setup(ONE_MACHINE_SLOT);
    let service = sb.serve();
    let first = delegate(&sb, &service, "first job", json!({}));
    assert!(sb.wait_until(WAIT, || launched(&sb, &first)));
    let second = delegate(&sb, &service, "second job", json!({}));
    assert!(sb.wait_until(WAIT, || {
        task(&sb, &service, &second)["queue"]["reason"] == "no_slot"
    }));
    let queue = task(&sb, &service, &second)["queue"].clone();
    assert_eq!(queue["limit"], "machine", "{queue}");
    assert_eq!(queue["capacity"], json!({"used": 1, "max": 1}), "{queue}");
    assert!(
        queue["since"].is_number() && queue["position"] == 1,
        "{queue}"
    );
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn r5_machine_pressure_holds_the_start_until_it_clears() {
    let sb = setup(TWO);
    let service = sb.serve();
    machine(&sb, json!({"pressure": 4}));
    let id = delegate(&sb, &service, "careful job", json!({}));
    assert!(sb.wait_until(WAIT, || {
        task(&sb, &service, &id)["queue"]["reason"] == "machine_memory_pressure"
    }));
    assert_eq!(task(&sb, &service, &id)["queue"]["limit"], "machine");
    assert!(!launched(&sb, &id));
    machine(&sb, json!({"pressure": 1}));
    assert!(sb.wait_until(WAIT, || launched(&sb, &id)), "never started");
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn r10_a_blocked_runner_is_avoided_by_the_next_unpinned_task() {
    let sb = setup(TWO);
    fs::write(
        sb.pacer_home().join("blocked.json"),
        r#"{"codex":{"reason":"manual","until":null}}"#,
    )
    .unwrap();
    let service = sb.serve();
    let id = delegate(&sb, &service, "unpinned job", json!({}));
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id)),
        "{}",
        task(&sb, &service, &id)
    );
    assert_eq!(task(&sb, &service, &id)["executor"], "grok");
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn q3_a_requested_executor_the_strategy_dropped_fails_the_task() {
    let sb = setup(TWO);
    let service = sb.serve();
    machine(&sb, json!({"pressure": 4}));
    let id = delegate(&sb, &service, "pinned job", json!({"executor": "grok"}));
    assert!(
        sb.wait_until(WAIT, || {
            task(&sb, &service, &id)["queue"]["reason"] == "machine_memory_pressure"
        }),
        "{}",
        task(&sb, &service, &id)
    );
    // The strategy loses grok while the task waits.
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n",
    )
    .unwrap();
    assert!(sb.wait_until(WAIT, || task(&sb, &service, &id)["state"] == "failed"));
    let t = task(&sb, &service, &id);
    assert_eq!(
        t["summary"], "grok was removed while the task waited",
        "{t}"
    );
    assert!(!launched(&sb, &id));
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn q4_and_d8_a_paused_drain_changes_nothing_and_runs_after_resume() {
    let sb = setup(TWO);
    let service = sb.serve();
    let reply = sb.http(&service, "delegation.pause", json!({"for": "1h"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = delegate(&sb, &service, "paused job", json!({}));
    assert_eq!(task(&sb, &service, &id)["queue"]["reason"], "paused");
    // Give the loop time to tick a few times; nothing may change.
    std::thread::sleep(Duration::from_secs(3));
    let t = task(&sb, &service, &id);
    assert_eq!(t["state"], "queued", "{t}");
    assert_eq!(t["queue"]["reason"], "paused", "{t}");
    assert!(!launched(&sb, &id));
    let reply = sb.http(&service, "delegation.resume", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(sb.wait_until(WAIT, || launched(&sb, &id)), "never ran");
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn a_launch_the_seam_refuses_puts_the_task_back_and_it_starts_after() {
    let sb = setup(TWO);
    fs::write(sb.pacer_home().join(".test-launch-fails"), "").unwrap();
    let service = sb.serve();
    let id = delegate(&sb, &service, "retried job", json!({}));
    std::thread::sleep(Duration::from_secs(3));
    let t = task(&sb, &service, &id);
    assert!(
        t["state"] == "queued" || t["state"] == "running",
        "never settled: {t}"
    );
    assert!(!launched(&sb, &id));
    fs::remove_file(sb.pacer_home().join(".test-launch-fails")).unwrap();
    assert!(sb.wait_until(WAIT, || launched(&sb, &id)), "never started");
    drop(service);
    no_service_manager_call(&sb);
}
