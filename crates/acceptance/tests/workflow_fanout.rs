#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S6.W3 scenarios: fan-out joins, branch skip and retry, `workflow auto` with `run.choose`, and
//! `choose_workflow` refusals on the Rust engine with the core off. Step tasks run against the
//! stub Claude agent first on `PATH`: the first two agent runs end at once (no step result, so
//! the branch fails), every later one waits until it is stopped. `launchctl` and `systemctl` are
//! recording stubs; `HOME` and `PACER_HOME` are temporary.
//!
//! A branch that ends `done` needs `step.result` from its task, which needs the attempt
//! credential the runner does not issue yet (S6.W2 open item): the done paths of the joins are
//! covered by the `pacer-workflow-run` unit tests, not here. `run.choose` is called with a run
//! grant the test writes into the store, as an orchestrator turn (S6.W5, W6) would hold one.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

const CHILD: &str = "id: child\nversion: 1\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Fine?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";

fn fan(join: &str) -> String {
    format!(
        "id: fan\nversion: 1\nsteps:\n  f:\n    type: fanout\n    branches: [a, b, c]\n    each:\n      type: agent\n      kind: debug\n      prompt: look at {{{{branch}}}}\n    join: {join}\n  done:\n    type: end\nedges:\n  - [f, done]\n"
    )
}

fn picker(from: &str) -> String {
    format!(
        "id: pick\nversion: 1\nsteps:\n  choose:\n    type: choose_workflow\n    from: [{from}]\n  done:\n    type: end\nedges:\n  - [choose, done]\n"
    )
}

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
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
    let scenarios = sb.scratch("claude-scenario");
    let quick = Scenario {
        turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
        ..Scenario::default()
    };
    let slow = Scenario {
        turns: vec![vec![Act::text("working"), Act::WaitInterrupt]],
        ..Scenario::default()
    };
    fs::write(scenarios.join("quick.json"), quick.to_json().to_string()).unwrap();
    fs::write(scenarios.join("slow.json"), slow.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    // `mkdir` is atomic: exactly two agent runs take a quick slot, whatever their order.
    let dir = scenarios.display();
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\nif [ -n \"$PACER_CANARY_MARKER\" ]; then exec '{0}' \"$@\"; fi\ncase \"$*\" in\n  *--version*) exec '{0}' \"$@\" ;;\n  *stream-json*)\n    if mkdir '{dir}/slot1' 2>/dev/null || mkdir '{dir}/slot2' 2>/dev/null; then s=quick; else s=slow; fi\n    PACER_STUB_CLAUDE_SCENARIO=\"{dir}/$s.json\" exec '{0}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    sb
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn start(sb: &Sandbox, service: &Service, workflow: &str) -> Value {
    ok(
        sb,
        service,
        "run.start",
        json!({"workflow": workflow, "repo": sb.repo().display().to_string(), "brief": "do the thing"}),
    )
}

fn get(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(sb, service, "run.get", json!({"id": id}))
}

fn rows<'a>(run: &'a Value, step: &str) -> Vec<&'a Value> {
    run["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["stepId"] == step)
        .collect()
}

fn joins(run: &Value) -> usize {
    rows(run, "f")
        .iter()
        .filter(|s| s.get("branch").is_none())
        .count()
}

/// Every step task of the run has settled.
fn tasks_settled(sb: &Sandbox, service: &Service, id: &str) -> bool {
    get(sb, service, id)["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["taskId"].as_str())
        .all(|t| {
            let task = ok(sb, service, "task.get", json!({"id": t}));
            matches!(
                task["state"].as_str(),
                Some("done" | "failed" | "stopped" | "limit")
            )
        })
}

/// A live run grant for `run`, as an orchestrator turn holds one (hashed at rest).
fn grant(sb: &Sandbox, run: &str) -> String {
    use sha2::{Digest, Sha256};
    let token = format!("prg_{}", "c3".repeat(32));
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute_batch("CREATE TABLE IF NOT EXISTS work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL DEFAULT 'work', conversation_id TEXT NOT NULL DEFAULT '');")
        .unwrap();
    db.execute("INSERT OR REPLACE INTO workflow_turns(id, run_id, planner, status, started_at, deadline) VALUES ('turn-1', ?, 'claude-code', 'running', 1, 4e12)", [run]).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?1, 'turn-1', 0, 4e12, 0, 'run', ?2)",
        rusqlite::params![hash, run],
    )
    .unwrap();
    token
}

#[test]
fn a_failed_branch_is_dismissed_or_retried_while_the_join_waits() {
    let sb = setup();
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    ok(&sb, &service, "workflow.add", json!({"source": fan("any")}));
    let id = start(&sb, &service, "fan")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Two branches end without a result and fail; the third keeps the join `any` waiting.
    assert!(
        sb.wait_until(WAIT, || {
            let run = get(&sb, &service, &id);
            let failed = rows(&run, "f")
                .iter()
                .filter(|s| s["status"] == "failed")
                .count();
            failed == 2
        }),
        "two branches never failed: {}",
        get(&sb, &service, &id)
    );
    let run = get(&sb, &service, &id);
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(joins(&run), 0, "{run}");
    let branches = rows(&run, "f");
    assert_eq!(branches.len(), 3, "{run}");
    assert!(branches.iter().all(|s| s["taskId"].is_string()), "{run}");
    let failed: Vec<String> = branches
        .iter()
        .filter(|s| s["status"] == "failed")
        .map(|s| s["branch"].as_str().unwrap().to_owned())
        .collect();
    let running = (*branches.iter().find(|s| s["status"] == "running").unwrap()).clone();
    for s in &branches {
        assert_eq!(
            s["error"].as_str().unwrap_or("no step result"),
            "no step result"
        );
    }
    // Without a branch the step names its open failures.
    let ambiguous = sb.http(
        &service,
        "step.skip",
        json!({"id": id, "step": "f", "expect_rev": run["run"]["rev"]}),
    );
    assert_eq!(ambiguous.status, 400, "{}", ambiguous.body);
    assert!(
        ambiguous.body.contains("several open failures"),
        "{}",
        ambiguous.body
    );
    // Skip one: dismissed, the join and the other branches unchanged.
    let skipped = ok(
        &sb,
        &service,
        "step.skip",
        json!({"id": id, "step": "f", "branch": failed[0], "expect_rev": run["run"]["rev"]}),
    );
    assert_eq!(skipped["action"]["mode"], "dismiss", "{skipped}");
    let after = get(&sb, &service, &id);
    let dismissed = rows(&after, "f")
        .into_iter()
        .find(|s| s["branch"] == failed[0].as_str())
        .unwrap()
        .clone();
    assert_eq!(dismissed["status"], "failed", "{after}");
    assert!(dismissed["advancedAt"].is_number(), "{after}");
    assert_eq!(joins(&after), 0, "{after}");
    assert_eq!(after["run"]["status"], "running", "{after}");
    // Retry the other: a new attempt for that branch only.
    let retried = ok(
        &sb,
        &service,
        "step.retry",
        json!({"id": id, "step": "f", "branch": failed[1], "expect_rev": after["run"]["rev"]}),
    );
    assert_eq!(retried["action"]["mode"], "retry", "{retried}");
    let after = get(&sb, &service, &id);
    let fan_rows = rows(&after, "f");
    assert_eq!(fan_rows.len(), 4, "{after}");
    let second = fan_rows
        .iter()
        .find(|s| s["attempt"] == 2)
        .unwrap_or_else(|| panic!("no second attempt: {after}"));
    assert_eq!(second["branch"], failed[1].as_str(), "{after}");
    assert!(
        second["trigger"].as_str().unwrap().starts_with("retry:1:"),
        "{after}"
    );
    let still = fan_rows
        .iter()
        .find(|s| s["branch"] == running["branch"])
        .unwrap();
    assert_eq!(still["taskId"], running["taskId"], "{after}");
    assert_eq!(joins(&after), 0, "{after}");
    // The retried branch's task is delegated (and waits, like the third branch).
    assert!(
        sb.wait_until(WAIT, || rows(&get(&sb, &service, &id), "f")
            .iter()
            .any(|s| s["attempt"] == 2 && s["taskId"].is_string())),
        "the retry was never delegated: {}",
        get(&sb, &service, &id)
    );
    let run = get(&sb, &service, &id);
    ok(
        &sb,
        &service,
        "run.stop",
        json!({"id": id, "expect_rev": run["run"]["rev"]}),
    );
    assert!(
        sb.wait_until(WAIT, || tasks_settled(&sb, &service, &id)),
        "step tasks still live after the stop: {}",
        get(&sb, &service, &id)
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn a_join_all_fires_once_on_a_failed_branch_and_stops_the_others() {
    let sb = setup();
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    ok(&sb, &service, "workflow.add", json!({"source": fan("all")}));
    let id = start(&sb, &service, "fan")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        sb.wait_until(WAIT, || get(&sb, &service, &id)["run"]["status"]
            == "failed"),
        "the run never failed: {}",
        get(&sb, &service, &id)
    );
    let run = get(&sb, &service, &id);
    assert_eq!(run["run"]["reason"], "step f no step result", "{run}");
    assert_eq!(joins(&run), 1, "{run}");
    assert!(
        sb.wait_until(WAIT, || tasks_settled(&sb, &service, &id)),
        "the other branches were never stopped: {}",
        get(&sb, &service, &id)
    );
    let run = get(&sb, &service, &id);
    assert_eq!(joins(&run), 1, "the join fired twice: {run}");
    assert!(
        rows(&run, "f")
            .iter()
            .any(|s| s["status"] == "stopped" && s.get("branch").is_some()),
        "{run}"
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn workflow_auto_runs_the_router_and_run_choose_starts_a_child_under_it() {
    let sb = setup();
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    ok(&sb, &service, "workflow.add", json!({"source": CHILD}));
    let router = start(&sb, &service, "auto");
    assert_eq!(router["workflow"], "pacer-dev/router", "{router}");
    assert_eq!(router["status"], "waiting", "{router}");
    let id = router["id"].as_str().unwrap().to_owned();
    let got = get(&sb, &service, &id);
    assert_eq!(rows(&got, "choose")[0]["status"], "waiting", "{got}");
    let choice = json!({"id": id, "step": "choose", "workflow": "child", "reason": "it fits"});
    // The person (no run grant) may not choose.
    let refused = sb.http(&service, "run.choose", choice.clone());
    assert_ne!(refused.status, 200, "{}", refused.body);
    assert!(
        refused.body.contains("requires a live run grant"),
        "{}",
        refused.body
    );
    let other = start(&sb, &service, "auto");
    let other_id = other["id"].as_str().unwrap();
    let token = grant(&sb, other_id);
    let refused = sb.http_with_token(&service, &token, "run.choose", choice.clone());
    assert_ne!(refused.status, 200, "{}", refused.body);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute("UPDATE work_grants SET revoked = 1 WHERE kind = 'run'", [])
        .unwrap();
    let refused = sb.http_with_token(&service, &token, "run.choose", choice.clone());
    assert_ne!(refused.status, 200, "{}", refused.body);
    let work = format!("pwg_{}", "d4".repeat(32));
    use sha2::{Digest, Sha256};
    let hash = hex::encode(Sha256::digest(work.as_bytes()));
    let task = "t-20261211-120000-abcd";
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store.create(&json!({"id": task, "rev": 1, "createdAt": 1, "title": "fixture", "kind": "debug", "brief": {"goal": "fixture", "repo": sb.repo()}, "state": "queued", "attempts": []}), 1.0).unwrap();
    store
        .update_current(task, 2.0, |record| {
            record["state"] = json!("running");
            Ok(())
        })
        .unwrap();
    drop(store);
    db.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, ?, 1, 4e12, 0, 'work', '')", rusqlite::params![hash, task]).unwrap();
    let refused = sb.http_with_token(&service, &work, "run.choose", choice.clone());
    assert_ne!(refused.status, 200, "{}", refused.body);
    assert!(
        refused
            .body
            .contains("Operation is not allowed by this work grant"),
        "{}",
        refused.body
    );
    drop(db);
    let token = grant(&sb, &id);
    let reply = sb.http_with_token(&service, &token, "run.choose", choice);
    assert_eq!(reply.status, 200, "{}", reply.body);
    let child = reply.json()["result"].clone();
    assert_eq!(child["parentRunId"], id.as_str(), "{child}");
    assert_eq!(child["parentStep"], "choose", "{child}");
    assert_eq!(child["workflow"], "child", "{child}");
    let child_id = child["id"].as_str().unwrap().to_owned();
    let got = get(&sb, &service, &id);
    assert_eq!(
        rows(&got, "choose")[0]["result"]["childRunId"],
        child_id.as_str(),
        "{got}"
    );
    // The child runs and ends; its end finishes the router's choose step and the router.
    let c = get(&sb, &service, &child_id);
    assert_eq!(c["run"]["status"], "waiting", "{c}");
    ok(
        &sb,
        &service,
        "run.answer",
        json!({"id": child_id, "step": "q", "answer": "yes", "expect_rev": c["run"]["rev"]}),
    );
    let done = get(&sb, &service, &id);
    assert_eq!(done["run"]["status"], "done", "{done}");
    let step = &rows(&done, "choose")[0];
    assert_eq!(step["status"], "done", "{done}");
    assert_eq!(step["result"]["status"], "done", "{done}");
    assert_eq!(step["result"]["child"]["id"], child_id.as_str(), "{done}");
    drop(service);
    quiet(&sb);
}

#[test]
fn a_choose_step_without_a_valid_choice_fails_and_a_disabled_choice_is_refused() {
    let sb = setup();
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    ok(
        &sb,
        &service,
        "workflow.add",
        json!({"source": picker("missing/one")}),
    );
    let failed = start(&sb, &service, "pick");
    assert_eq!(failed["status"], "waiting", "{failed}");
    let failed_id = failed["id"].as_str().unwrap();
    let before = get(&sb, &service, failed_id);
    assert_eq!(rows(&before, "choose")[0]["status"], "failed", "{before}");
    ok(
        &sb,
        &service,
        "step.retry",
        json!({"id": failed_id, "step": "choose", "expect_rev": before["run"]["rev"]}),
    );
    let retried = get(&sb, &service, failed_id);
    assert!(
        rows(&retried, "choose")
            .iter()
            .any(|row| row["attempt"] == 2 && row["status"] == "failed"),
        "{retried}"
    );
    ok(
        &sb,
        &service,
        "step.skip",
        json!({"id": failed_id, "step": "choose", "expect_rev": retried["run"]["rev"]}),
    );
    assert_eq!(get(&sb, &service, failed_id)["run"]["status"], "done");
    // A choice the start gate refuses is refused with the gate's reason; the step still waits.
    ok(&sb, &service, "workflow.add", json!({"source": CHILD}));
    let second = picker("child").replace("version: 1", "version: 2");
    ok(&sb, &service, "workflow.add", json!({"source": second}));
    let id = start(&sb, &service, "pick")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(
        "UPDATE workflow_defs SET disabled = 1 WHERE id = 'child'",
        [],
    )
    .unwrap();
    let token = grant(&sb, &id);
    let reply = sb.http_with_token(
        &service,
        &token,
        "run.choose",
        json!({"id": id, "step": "choose", "workflow": "child", "reason": "r"}),
    );
    assert_ne!(reply.status, 200, "{}", reply.body);
    assert!(
        reply.body.contains("workflow 'child@1' is disabled"),
        "{}",
        reply.body
    );
    let got = get(&sb, &service, &id);
    assert_eq!(rows(&got, "choose")[0]["status"], "waiting", "{got}");
    assert!(rows(&got, "choose")[0].get("result").is_none(), "{got}");
    drop(service);
    quiet(&sb);
}
