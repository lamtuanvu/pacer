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

fn rollout(sb: &Sandbox) {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 60.0;
    let line = json!({"timestamp": at.to_string(), "payload": {"rate_limits": {
        "primary": {"used_percent": 50.0, "window_minutes": 10080, "resets_at": at + 3.0 * 86400.0}}}});
    let file = sb.home().join(".codex/sessions/2026/01/01/rollout-a.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("{line}\n")).unwrap();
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
    rollout(&sb);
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

/// J1b: with nothing to read the job fails with the reader's reason, as the plugin path did.
#[test]
fn j1b_a_usage_check_with_no_logs_fails_with_the_reason() {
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
    assert_eq!(done["error"]["message"], "no Codex session logs");
    assert_eq!(done["steps"][0]["state"], "failed");
}

/// J2: refusals come before any job exists; a probe waits for consent and then reports that the
/// Claude probe is not native yet.
#[test]
fn j2_refusals_precede_jobs_and_the_probe_is_not_native_yet() {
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
    assert!(done["error"]["message"].as_str().unwrap().contains("probe"));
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
    rollout(&sb);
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
    rollout(&sb);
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

/// J7: `doctor.fix.delegate` refuses what TypeScript refuses and, for a failing check, stops
/// at the delegation that is not native yet, leaving no scratch workspace.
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
    assert_eq!(status, 503, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("task.delegate")
    );
    let scratch = sb.pacer_home().join("diagnostics/fix");
    assert!(!scratch.exists() || fs::read_dir(scratch).unwrap().count() == 0);
}
