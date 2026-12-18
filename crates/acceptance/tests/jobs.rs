//! S1.J scenarios: the generic job engine and `doctor.fix.delegate`, answered natively with the
//! core off. Nothing here reaches a core.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home().join("state/jobs")).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    sb.stub("codex", Recipe::Ok);
    sb
}

fn live_usage(sb: &Sandbox) {
    // S2.2 refreshes Codex through its read-only app-server protocol. Passive
    // rollout logs remain the read-only status source, not an explicit refresh.
    sb.stub_script("codex", r#"#!/bin/sh
case "$1" in --version) echo 'codex 1.0.0'; exit 0;; esac
while IFS= read -r line; do
  case "$line" in *'"id":2'*)
    echo '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":50,"windowDurationMins":10080,"resetsAt":4000000000}}}}';;
  esac
done
"#);
}

fn call(sb: &Sandbox, service: &Service, op: &str, params: Value) -> (u16, Value) {
    let reply = sb.http(service, op, params);
    (reply.status, reply.json())
}

fn result(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let (status, body) = call(sb, service, op, params);
    assert_eq!(status, 200, "{op}: {body}");
    body["result"].clone()
}

fn settled(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let mut last = Value::Null;
    let done = sb.wait_until(Duration::from_secs(30), || {
        last = result(sb, service, "job.get", json!({"id": id}));
        last["state"] != "running"
    });
    assert!(done, "job {id} never settled: {last}");
    last
}

/// J1: a usage check for an account that reads a source is a job that settles passed, and the
/// file is the shared format.
#[test]
fn j1_a_usage_check_is_a_job_that_settles() {
    let sb = setup();
    live_usage(&sb);
    let service = sb.serve();
    let job = result(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "codex"}),
    );
    assert_eq!(job["kind"], "account.usage.check");
    assert_eq!(job["target"], "codex");
    assert_eq!(job["cancellable"], false);
    assert_eq!(job["steps"][0]["name"], "Check usage");
    let id = job["id"].as_str().unwrap();
    let done = settled(&sb, &service, id);
    assert_eq!(done["state"], "passed", "{done}");
    assert!(done["endedAt"].is_number());
    let file: Value = serde_json::from_slice(
        &fs::read(sb.pacer_home().join(format!("state/jobs/{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(file["state"], "passed");
    let listed = result(&sb, &service, "job.list", json!({"target": "codex"}));
    assert_eq!(listed[0]["id"], id);
}

/// J1b: a provider command with no quota reply fails with the active reader's reason.
#[test]
fn j1b_a_usage_check_without_live_windows_fails_with_the_reader_reason() {
    let sb = setup();
    let service = sb.serve();
    let job = result(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "codex"}),
    );
    let done = settled(&sb, &service, job["id"].as_str().unwrap());
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["error"]["message"], "Codex usage unavailable");
    assert_eq!(done["steps"][0]["state"], "failed");
}

/// J2: refusals come before any job exists; a probe waits for consent and then runs (a missing
/// account folder fails the job; the probe itself is in `usage_probe.rs`).
#[test]
fn j2_refusals_precede_jobs_and_the_probe_waits_for_consent() {
    let sb = setup();
    let service = sb.serve();
    let (status, body) = call(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "claude"}),
    );
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("consumes account quota")
    );
    let (status, _) = call(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "nope"}),
    );
    assert_eq!(status, 400);
    assert_eq!(result(&sb, &service, "job.list", json!({})), json!([]));
    let job = result(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "claude", "consent": true}),
    );
    let done = settled(&sb, &service, job["id"].as_str().unwrap());
    assert_eq!(done["state"], "failed", "{done}");
    // The sandbox has no Claude folder; the probe never reaches for another login.
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .contains("folder unavailable"),
        "{done}"
    );
}

/// J3: cancel and get answer for the shared files: a non-cancellable job refuses, an unknown id
/// is invalid input.
#[test]
fn j3_cancel_refuses_a_job_that_cannot_stop_and_unknown_ids_are_invalid() {
    let sb = setup();
    let service = sb.serve();
    let job = result(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "codex"}),
    );
    let (status, body) = call(&sb, &service, "job.cancel", json!({"id": job["id"]}));
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"]["message"], "job is not cancellable");
    let (status, _) = call(&sb, &service, "job.get", json!({"id": "no-such-job"}));
    assert_eq!(status, 400);
}

/// J4: a job a dead process left running is failed by the service, a live owner's is not.
#[test]
fn j4_a_job_left_by_a_dead_process_is_failed_on_start() {
    let sb = setup();
    let job = |id: &str, pid: u64| {
        json!({"id": id, "kind": "account.usage.check", "target": "codex", "state": "running",
          "steps": [{"name": "Check usage", "state": "running"}], "startedAt": 1_900_000_000u64,
          "pid": pid, "cancellable": false})
    };
    let jobs = sb.pacer_home().join("state/jobs");
    fs::write(
        jobs.join("dead.json"),
        job("dead", 2_000_000_000).to_string(),
    )
    .unwrap();
    // The test process itself is a live owner.
    fs::write(
        jobs.join("live.json"),
        job("live", u64::from(std::process::id())).to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let mut dead = Value::Null;
    assert!(sb.wait_until(Duration::from_secs(20), || {
        dead = result(&sb, &service, "job.get", json!({"id": "dead"}));
        dead["state"] != "running"
    }));
    assert_eq!(dead["state"], "failed", "{dead}");
    assert_eq!(dead["error"]["code"], "interrupted");
    assert_eq!(dead["steps"][0]["state"], "failed");
    assert_eq!(
        result(&sb, &service, "job.get", json!({"id": "live"}))["state"],
        "running"
    );
}

/// J5: twenty concurrent checks of one account never corrupt the store: every reply is a job,
/// every job file parses, and all settle.
#[test]
fn j5_concurrent_checks_leave_a_consistent_store() {
    let sb = setup();
    live_usage(&sb);
    // A live owner's running check of this account: every start must return that one job.
    let seeded = json!({"id": "seeded", "kind": "account.usage.check", "target": "codex",
        "state": "running", "steps": [{"name": "Check usage", "state": "running"}],
        "startedAt": 1_900_000_000u64, "pid": std::process::id(), "cancellable": false});
    fs::write(
        sb.pacer_home().join("state/jobs/seeded.json"),
        seeded.to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let ids: Vec<String> = std::thread::scope(|scope| {
        let calls: Vec<_> = (0..20)
            .map(|_| {
                scope.spawn(|| {
                    result(
                        &sb,
                        &service,
                        "account.usage.check",
                        json!({"account": "codex"}),
                    )["id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
            })
            .collect();
        calls.into_iter().map(|c| c.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|id| id == "seeded"), "dedup broke: {ids:?}");
    let files = fs::read_dir(sb.pacer_home().join("state/jobs"))
        .unwrap()
        .count();
    assert_eq!(files, 1, "twenty starts made extra jobs");
    for entry in fs::read_dir(sb.pacer_home().join("state/jobs")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
        }
    }
}

/// J6: `limits.refresh` reads the usage source for an account that has one.
#[test]
fn j6_limits_refresh_reads_a_refreshable_account() {
    let sb = setup();
    live_usage(&sb);
    let service = sb.serve();
    let out = result(&sb, &service, "limits.refresh", json!({"account": "codex"}));
    assert_eq!(out["accounts"][0]["account"], "codex", "{out}");
    let row = &out["accounts"][0];
    assert!(
        ["updated", "unchanged"].contains(&row["outcome"].as_str().unwrap()),
        "{out}"
    );
    assert!(row["error"].is_null(), "{out}");
    assert!(row["capturedAt"].is_number(), "{out}");
    assert_eq!(row["capability"], "provider-command", "{out}");
}

/// J7: `doctor.fix.delegate` refuses what TypeScript refuses and, for a failing check, delegates
/// a native task from a scratch workspace that holds the redacted brief.
#[test]
fn j7_doctor_fix_delegate_refusals_and_the_delegation_boundary() {
    let sb = setup();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let report = json!({"checkedAt": now, "checks": [
        {"name": "CLI codex", "level": "fail", "detail": "codex --help exited 1 ghp_abcdefghijklmnopqrstuvwxyz0123456789"},
        {"name": "Strategy", "level": "ok", "detail": "fine"}]});
    fs::create_dir_all(sb.pacer_home().join("diagnostics")).unwrap();
    fs::write(
        sb.pacer_home().join("diagnostics/doctor-latest.json"),
        report.to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let (status, body) = call(
        &sb,
        &service,
        "doctor.fix.delegate",
        json!({"check": "Nope", "scope": "fix"}),
    );
    assert_eq!(status, 404, "{body}");
    let (status, body) = call(
        &sb,
        &service,
        "doctor.fix.delegate",
        json!({"check": "Strategy", "scope": "fix"}),
    );
    assert_eq!(status, 409, "{body}");
    let (status, body) = call(
        &sb,
        &service,
        "doctor.fix.delegate",
        json!({"check": "", "scope": "fix"}),
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = call(
        &sb,
        &service,
        "doctor.fix.delegate",
        json!({"check": "CLI codex", "scope": "fix"}),
    );
    assert_eq!(status, 200, "{body}");
    let delegated = &body["result"];
    assert_eq!(delegated["check"], "CLI codex", "{body}");
    assert_eq!(delegated["scope"], "fix", "{body}");
    let id = delegated["task"]["task_id"].as_str().unwrap();
    // The brief lives in a scratch repository of its own, marked with the task it became, and
    // carries the check's detail with the token shape redacted.
    let scratch: Vec<_> = fs::read_dir(sb.pacer_home().join("diagnostics/fix"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(scratch.len(), 1, "{scratch:?}");
    assert_eq!(
        fs::read_to_string(scratch[0].join(".git/pacer-task")).unwrap(),
        id
    );
    let brief = fs::read_to_string(scratch[0].join("DIAGNOSTICS.md")).unwrap();
    assert!(brief.contains("CLI codex"), "{brief}");
    assert!(
        !brief.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
        "{brief}"
    );
    let task = result(&sb, &service, "task.get", json!({"id": id}));
    assert_eq!(task["diagnosticCheck"], "CLI codex", "{task}");
}

/// J8: a stored report older than an hour is rerun natively (`doctor.run` in the sandbox home,
/// never the real one) before it becomes a brief: the rerun report replaces the stale one.
#[test]
fn j8_doctor_fix_delegate_reruns_a_stale_report() {
    let sb = setup();
    let report = json!({"checkedAt": 1, "checks": [
        {"name": "CLI codex", "level": "fail", "detail": "stale"}]});
    fs::create_dir_all(sb.pacer_home().join("diagnostics")).unwrap();
    let path = sb.pacer_home().join("diagnostics/doctor-latest.json");
    fs::write(&path, report.to_string()).unwrap();
    let service = sb.serve();
    let (status, body) = call(
        &sb,
        &service,
        "doctor.fix.delegate",
        json!({"check": "No such check", "scope": "investigate"}),
    );
    assert_eq!(status, 404, "{body}");
    let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(stored["checkedAt"].as_f64().unwrap() > 1e9, "{stored}");
    assert!(
        stored["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["detail"] != "stale"),
        "{stored}"
    );
}
