#![allow(clippy::unwrap_used)]
//! S1.15 step 5: the native snapshot with the core off. `GET /v3/snapshot` and `snapshot.get`
//! (HTTP and stdio) compose the S1 sections from the service's own files and status, answer a full
//! snapshot on a cold start, and name every part with no native source in `snapshot.degraded`
//! (never an empty list while a part is missing). FIX3: `repo` scopes the status to a project
//! policy. Stub agents only; nothing reaches a core, a network or a real agent.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    for agent in ["claude", "codex", "grok", "cursor", "agy", "opencode"] {
        sb.stub(agent, Recipe::Ok);
    }
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    sb
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// The sections no native source feeds yet, as `(section, slice)`.
const DEGRADED: [(&str, &str); 4] = [
    ("setup", "S4"),
    ("service", "S4"),
    ("service", "S5"),
    ("attention", "S5"),
];

fn assert_degraded(snapshot: &Value) {
    let listed: Vec<(String, String)> = snapshot["degraded"]
        .as_array()
        .unwrap_or_else(|| panic!("no degraded list: {snapshot}"))
        .iter()
        .map(|d| {
            (
                d["section"].as_str().unwrap().to_owned(),
                d["slice"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = DEGRADED
        .iter()
        .map(|(s, l)| ((*s).to_owned(), (*l).to_owned()))
        .collect();
    assert_eq!(listed, expected, "{}", snapshot["degraded"]);
}

/// The S1 sections hold real values: the delegated task, its counts and run rows, the machine and
/// service identity, and the strategy's executors.
fn assert_s1_sections(snapshot: &Value, id: &str) {
    let task = snapshot["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("no tasks in the snapshot: {snapshot}"))
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("task {id} is not in the snapshot: {}", snapshot["tasks"]));
    assert_eq!(task["goal"], "note", "{task}");
    assert!(snapshot["counts"].is_object(), "{}", snapshot["counts"]);
    assert!(snapshot["today"].is_object(), "{}", snapshot["today"]);
    assert!(snapshot["runs"].is_array(), "{}", snapshot["runs"]);
    assert!(snapshot["attention"].is_array());
    assert!(snapshot["strategies"].is_array());
    assert_eq!(
        snapshot["planner"]["runner"], "claude-code",
        "{}",
        snapshot["planner"]
    );
    assert!(
        snapshot["executors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "codex"),
        "{}",
        snapshot["executors"]
    );
    assert!(
        snapshot["machine"]["os"]
            .as_str()
            .is_some_and(|os| !os.is_empty())
    );
    assert!(snapshot["machine"]["arch"].is_string());
    assert!(snapshot["machine"]["open"].is_boolean());
    assert_eq!(snapshot["service"]["protocol"], "3.0.0");
    assert!(
        snapshot["service"]["pid"]
            .as_u64()
            .is_some_and(|pid| pid > 0)
    );
    assert_eq!(snapshot["policy"]["mode"], "open", "{}", snapshot["policy"]);
}

/// Keys whose values differ between two reads of one service (clocks, pids, host load).
const VOLATILE: [&str; 13] = [
    "seq",
    "evaluatedAt",
    "pid",
    "startedAt",
    "loadPerCore",
    "memoryPressure",
    "updatedAt",
    "since",
    "at",
    "now",
    "checkedAt",
    "generatedAt",
    "age_s",
];

/// The snapshot with the volatile keys removed, for whole-snapshot comparison.
fn steady(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| !VOLATILE.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), steady(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(steady).collect()),
        other => other.clone(),
    }
}

fn http_snapshot(sb: &Sandbox, service: &Service) -> Value {
    let reply = sb.http_raw(service, "GET", "/v3/snapshot");
    assert_eq!(reply.status, 200, "{}", reply.body);
    let body = reply.json();
    assert_eq!(body["protocol"], "3.0.0", "{body}");
    body["snapshot"].clone()
}

/// A cold service answers a full snapshot at once (not the `starting` stub), HTTP and stdio agree
/// on the S1 sections and on `degraded`, and a delegated task shows up in both.
#[test]
fn the_cold_snapshot_is_full_and_names_what_is_degraded() {
    let sb = setup();
    let service = sb.serve();
    let cold = http_snapshot(&sb, &service);
    assert!(cold["tasks"].is_array(), "{cold}");
    assert!(cold["strategies"].is_array(), "{cold}");
    assert!(cold["counts"].is_object(), "{cold}");
    assert_degraded(&cold);
    sb.wait_status_ready(&service);

    let task = ok(
        &sb,
        &service,
        "task.delegate",
        json!({"goal": "note", "repo": sb.repo().display().to_string(), "difficulty": "simple", "force": true}),
    );
    let id = task["task_id"].as_str().unwrap().to_owned();

    // The route's read cache serves a value up to a second old: wait for it to carry the task.
    let mut snapshot = Value::Null;
    assert!(
        sb.wait_until(Duration::from_secs(20), || {
            snapshot = http_snapshot(&sb, &service);
            snapshot["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|t| t["id"] == id))
        }),
        "the task never reached GET /v3/snapshot: {snapshot}"
    );
    assert_s1_sections(&snapshot, &id);
    assert_degraded(&snapshot);
    // The service answered the status from its own cache.
    assert!(snapshot["status"]["providers"].is_array(), "{snapshot}");

    // `snapshot.get` over HTTP and over stdio.
    let op = ok(&sb, &service, "snapshot.get", json!({}));
    assert_eq!(op["protocol"], "3.0.0", "{op}");
    assert_s1_sections(&op["snapshot"], &id);
    assert_degraded(&op["snapshot"]);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("snapshot.get", json!({}));
    let stdio = &reply["result"]["snapshot"];
    assert!(stdio.is_object(), "{reply}");
    assert_s1_sections(stdio, &id);
    assert_degraded(stdio);
    // Every section agrees across the three reads, apart from the volatile values. The route
    // alone overlays the service's `status`, so that key is left out.
    let http_after = http_snapshot(&sb, &service);
    let keys = |snap: &Value| -> Vec<String> {
        snap.as_object()
            .unwrap()
            .keys()
            .filter(|key| *key != "status")
            .cloned()
            .collect()
    };
    assert_eq!(keys(stdio), keys(&op["snapshot"]));
    assert_eq!(keys(stdio), keys(&http_after));
    for key in keys(stdio) {
        assert_eq!(steady(&stdio[&key]), steady(&op["snapshot"][&key]), "{key}");
        assert_eq!(steady(&stdio[&key]), steady(&http_after[&key]), "{key}");
    }
    // With the status ready the snapshot is not the starting stub.
    assert!(
        !http_after["service"]["starting"].as_bool().unwrap_or(false),
        "{}",
        http_after["service"]
    );
    assert_eq!(rpc.finish(), Some(0));
    assert!(!sb.marker_present());
}

/// FIX3: `repo` on `routing.status` and `snapshot.get` scopes the status to the repository's
/// project policy, listing the runners it leaves out as excluded; a name no registry knows and a
/// bad type are refused.
#[test]
fn the_repo_param_scopes_status_to_the_project_policy() {
    let sb = setup();
    let service = sb.serve_ready();
    let repo = sb.repo().display().to_string();
    let set = ok(
        &sb,
        &service,
        "project.strategy.set",
        json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
    );
    assert_eq!(set["rev"], 1, "{set}");

    let plain = ok(&sb, &service, "routing.status", json!({}));
    let scoped = ok(&sb, &service, "routing.status", json!({"repo": repo}));
    let ids = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert!(
        ids(&plain["executors"]["excluded"])
            .iter()
            .all(|id| id != "claude-code"),
        "{plain}"
    );
    assert_eq!(ids(&scoped["executors"]["ranked"]), ["codex"], "{scoped}");
    let excluded = scoped["executors"]["excluded"].as_array().unwrap();
    let left_out = excluded.iter().find(|e| e["id"] == "claude-code").unwrap();
    assert!(
        left_out["reason"]
            .as_str()
            .unwrap()
            .starts_with("project policy ("),
        "{left_out}"
    );

    // `snapshot.get` takes the same param and answers a full snapshot (the wire carries no
    // status, so the excluded runners are only observable through `routing.status` above).
    let snapshot = ok(&sb, &service, "snapshot.get", json!({"repo": repo}));
    assert!(snapshot["snapshot"]["tasks"].is_array(), "{snapshot}");
    assert_degraded(&snapshot["snapshot"]);
    for (op, params) in [
        ("routing.status", json!({"repo": "no-such-repo"})),
        ("snapshot.get", json!({"repo": "no-such-repo"})),
        ("routing.status", json!({"repo": 3})),
        ("snapshot.get", json!({"other": 1})),
    ] {
        let reply = sb.http(&service, op, params.clone());
        assert!(reply.status >= 400, "{op} {params}: {}", reply.body);
        assert_eq!(
            reply.json()["error"]["code"],
            "invalid_input",
            "{op} {params}"
        );
    }
}

/// Over one `pacer api --stdio` session the policy is the real one on every `snapshot.get`, not
/// only the first (a later read finds the read model's status cache fresh and carries none).
#[test]
fn repeated_stdio_snapshots_keep_the_same_policy() {
    let sb = setup();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let mut policies = Vec::new();
    for _ in 0..3 {
        let reply = rpc.call("snapshot.get", json!({}));
        let snapshot = &reply["result"]["snapshot"];
        assert_eq!(snapshot["policy"]["mode"], "open", "{reply}");
        assert_degraded(snapshot);
        policies.push(snapshot["policy"].clone());
    }
    assert_eq!(policies[0], policies[1]);
    assert_eq!(policies[1], policies[2]);
    assert_eq!(rpc.finish(), Some(0));
}

/// `snapshot.get` over stdio on a home with no strategy file still reports the claude-code planner
/// and its executor row, as the TypeScript owner does (its fallback names the planner with no
/// accounts or routing). The app renders both sections from these two keys. The service's
/// `/v3/snapshot` has no status without a strategy and answers the empty sections in both owners.
#[test]
fn a_home_without_a_strategy_reports_the_planner_and_its_executor_row() {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    let service = sb.serve();
    sb.wait_status_ready(&service);
    let snapshot = http_snapshot(&sb, &service);
    assert!(snapshot["planner"].is_null(), "{snapshot}");
    assert_eq!(snapshot["executors"], json!([]), "{snapshot}");
    // The operation over stdio computes the status itself and has the rows.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("snapshot.get", json!({}));
    let stdio = &reply["result"]["snapshot"];
    assert_eq!(stdio["planner"]["agent"], "claude-code", "{reply}");
    assert_eq!(
        stdio["executors"][0]["id"], "claude-code#claude-code",
        "{reply}"
    );
    assert_eq!(rpc.finish(), Some(0));
}
