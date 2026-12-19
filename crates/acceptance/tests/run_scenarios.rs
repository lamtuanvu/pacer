#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.15.9c: the run parts of scenarios the S1 slices could only prove up to the queue.
//!
//! - M6 (run part): `dispatch.retry` on a done managed task queues `waiting_retry` and the
//!   next attempt resumes the recorded harness session (`--resume <id>`), with `attempts` growing.
//! - The drain's launcher selection: a `test-seams` build records launches and starts nothing
//!   unless the home holds the `.test-launch-real` marker, then it runs the attempt runner.
//! - P1 to P3 after a real run of each driver that can run here (claude and codex through the
//!   service; the ACP drivers are covered at the wrapper level in `acp_driver`): the core
//!   tripwire stays absent, the operations still owned by later slices say so (`unavailable`
//!   with `data.slice`, the CLI exits 69), and the snapshot has the S1 sections filled with the
//!   others named in `degraded`.
//!
//! Stub agents are first on `PATH`; `launchctl` and `systemctl` are recording stubs; `HOME` and
//! `PACER_HOME` are temporary.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const CODEX: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";
const WAIT: Duration = Duration::from_secs(90);

fn setup(strategy: &str, real: bool) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    if real {
        fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    }
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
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

/// The claude stub for protocol sessions: every start appends its arguments to the returned file.
fn claude(sb: &Sandbox, scenario: &Scenario) -> PathBuf {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("claude-starts").join("starts.log");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\nif [ -n \"$PACER_CANARY_MARKER\" ]; then exec '{2}' \"$@\"; fi\ncase \"$*\" in\n  *--version*) exec '{2}' \"$@\" ;;\n  *stream-json*) echo \"$*\" >> '{0}'; PACER_STUB_CLAUDE_SCENARIO='{1}' exec '{2}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            starts.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    starts
}

fn codex(sb: &Sandbox) {
    let file = sb.scratch("codex-scenario").join("scenario.json");
    fs::write(
        &file,
        pacer_acceptance::stubs::codex::Scenario::default()
            .to_json()
            .to_string(),
    )
    .unwrap();
    sb.stub("codex-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "codex",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  app-server) PACER_STUB_CODEX_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/codex-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-codex")
        ),
    );
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
}

fn starts(file: &PathBuf) -> Vec<String> {
    fs::read_to_string(file)
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn quick() -> Scenario {
    Scenario {
        turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
        ..Scenario::default()
    }
}

fn task(sb: &Sandbox, service: &Service, id: &str) -> Value {
    sb.http(service, "task.get", json!({"id": id})).json()["result"].clone()
}

fn wait_state(sb: &Sandbox, service: &Service, id: &str, attempts: usize, state: &str) -> Value {
    let reached =
        |t: &Value| t["state"] == state && t["attempts"].as_array().map_or(0, Vec::len) == attempts;
    assert!(
        sb.wait_until(WAIT, || reached(&task(sb, service, id))),
        "never reached {state} with {attempts} attempt(s): {}",
        task(sb, service, id)
    );
    task(sb, service, id)
}

fn delegate(sb: &Sandbox, service: &Service) -> String {
    let reply = sb.http(
        service,
        "task.delegate",
        json!({"goal": "note", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// M6, run part: the retry of a done managed task is queued as `waiting_retry` "Restart
/// requested", and the new attempt resumes the harness session the first one recorded.
#[test]
fn m6_a_retry_on_done_managed_work_resumes_the_recorded_harness_session() {
    let sb = setup(CLAUDE, true);
    let log = claude(&sb, &quick());
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let reply = sb.http(
        &service,
        "dispatch.submit",
        json!({"goal": "write the changelog entry", "repo": sb.repo().display().to_string(),
            "options": {}}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = wait_state(&sb, &service, &id, 1, "done");
    let session = first["attempts"][0]["harnessSession"]
        .as_str()
        .expect("the first attempt recorded its harness session")
        .to_owned();
    assert_eq!(starts(&log).len(), 1);
    // A done managed task is retried after a rejecting review.
    let rev = first["rev"].as_i64().unwrap();
    let review = sb.http(
        &service,
        "dispatch.review",
        json!({"id": id, "accepted": false, "note": "tighten it", "expect_rev": rev}),
    );
    assert_eq!(review.status, 200, "{}", review.body);
    let rev = task(&sb, &service, &id)["rev"].as_i64().unwrap();
    let retry = sb.http(
        &service,
        "dispatch.retry",
        json!({"id": id, "expect_rev": rev, "requestId": "retry-1", "feedback": "tighten the wording"}),
    );
    assert_eq!(retry.status, 200, "{}", retry.body);
    let second = wait_state(&sb, &service, &id, 2, "done");
    let argv = starts(&log);
    assert_eq!(argv.len(), 2, "{argv:?}");
    assert!(
        !argv[0].contains("--resume"),
        "the first attempt resumed something: {}",
        argv[0]
    );
    assert!(
        argv[1].contains(&format!("--resume {session}")),
        "the second attempt did not resume {session}: {}",
        argv[1]
    );
    assert_eq!(
        second["attempts"][1]["harnessSession"], session,
        "the resumed attempt reports the same session: {second}"
    );
    drop(service);
    quiet(&sb);
}

/// M6, refused: the harness no longer has the recorded session. A plain retry starts once more
/// as a fresh attempt with the feedback in its brief, as TS did, and is done; the resume is
/// not tried a second time.
#[test]
fn m6_a_resume_the_harness_refuses_falls_back_to_one_fresh_attempt() {
    let sb = setup(CLAUDE, true);
    let log = claude(&sb, &quick());
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let reply = sb.http(
        &service,
        "dispatch.submit",
        json!({"goal": "write the changelog entry", "repo": sb.repo().display().to_string(),
            "options": {}}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = wait_state(&sb, &service, &id, 1, "done");
    let session = first["attempts"][0]["harnessSession"]
        .as_str()
        .unwrap()
        .to_owned();
    // From now on the CLI refuses to resume a session.
    let file = sb.scratch("claude-scenario").join("scenario.json");
    let mut script: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    script["refuse_resume_session"] = json!(true);
    fs::write(&file, script.to_string()).unwrap();
    let rev = first["rev"].as_i64().unwrap();
    let review = sb.http(
        &service,
        "dispatch.review",
        json!({"id": id, "accepted": false, "note": "tighten it", "expect_rev": rev}),
    );
    assert_eq!(review.status, 200, "{}", review.body);
    let rev = task(&sb, &service, &id)["rev"].as_i64().unwrap();
    let retry = sb.http(
        &service,
        "dispatch.retry",
        json!({"id": id, "expect_rev": rev, "requestId": "retry-1", "feedback": "tighten the wording"}),
    );
    assert_eq!(retry.status, 200, "{}", retry.body);
    let last = wait_state(&sb, &service, &id, 3, "done");
    let argv = starts(&log);
    assert_eq!(argv.len(), 3, "{argv:?}");
    assert!(
        argv[1].contains(&format!("--resume {session}")),
        "the second attempt did not try the resume: {}",
        argv[1]
    );
    assert!(
        !argv[2].contains("--resume"),
        "the fallback resumed again: {}",
        argv[2]
    );
    assert!(
        last.to_string().contains("tighten the wording"),
        "the fresh attempt lost the feedback: {last}"
    );
    drop(service);
    quiet(&sb);
}

/// The seam launcher: without the marker a `test-seams` build only records the launch and no
/// agent starts; with it the attempt runner runs the task and nothing is recorded.
#[test]
fn the_seam_launcher_records_and_starts_nothing_without_the_real_marker() {
    let sb = setup(CLAUDE, false);
    let log = claude(&sb, &quick());
    let service = sb.serve();
    let id = delegate(&sb, &service);
    let recorded = sb.pacer_home().join(".test-launches.jsonl");
    assert!(
        sb.wait_until(WAIT, || fs::read_to_string(&recorded)
            .is_ok_and(|t| t.contains(&id))),
        "the seam never recorded the launch"
    );
    sb.wait_until(Duration::from_secs(3), || false);
    assert!(
        starts(&log).is_empty(),
        "an agent started: {:?}",
        starts(&log)
    );
    assert_eq!(task(&sb, &service, &id)["state"], "running");
    drop(service);
    quiet(&sb);
}

#[test]
fn the_real_marker_selects_the_attempt_runner_and_the_seam_records_nothing() {
    let sb = setup(CLAUDE, true);
    let log = claude(&sb, &quick());
    let service = sb.serve();
    let id = delegate(&sb, &service);
    wait_state(&sb, &service, &id, 1, "done");
    assert_eq!(starts(&log).len(), 1);
    assert!(
        !sb.pacer_home().join(".test-launches.jsonl").exists(),
        "the seam launcher ran beside the attempt runner"
    );
    drop(service);
    quiet(&sb);
}

/// P1 to P3 over one finished task.
fn process_checks(sb: &Sandbox, service: &Service, id: &str) {
    // P1: the tripwire.
    assert!(!sb.marker_present(), "the core tripwire ran");
    // P2: what a later slice still owns says so, on both doors.
    let reply = sb.http(service, "question.convert_prompt", json!({}));
    assert_eq!(reply.status, 503, "{}", reply.body);
    let error = &reply.json()["error"];
    assert_eq!(error["code"], "unavailable");
    assert!(error["data"]["slice"].is_string(), "{error}");
    let cli = sb.cli(&["strategy", "build"]);
    assert_eq!(cli.code, 69, "{}", cli.stderr);
    // P3: the S1 sections are filled and the rest is named.
    let snapshot = sb.http(service, "snapshot.get", json!({})).json()["result"]["snapshot"].clone();
    let listed = snapshot["tasks"].as_array().expect("tasks in the snapshot");
    let row = listed
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("task {id} is not in the snapshot: {}", snapshot["tasks"]));
    assert_eq!(row["state"], "done", "{row}");
    assert!(snapshot["counts"].is_object(), "{}", snapshot["counts"]);
    assert!(
        snapshot["executors"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    );
    let degraded = snapshot["degraded"].as_array().expect("a degraded list");
    assert!(!degraded.is_empty(), "{}", snapshot["degraded"]);
    for entry in degraded {
        assert!(
            entry["section"].is_string() && entry["slice"].is_string(),
            "{entry}"
        );
        assert!(
            !["tasks", "counts", "executors", "runs"].contains(&entry["section"].as_str().unwrap()),
            "an S1 section is degraded: {entry}"
        );
    }
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn p1_to_p3_hold_after_a_claude_run() {
    let mut sb = setup(CLAUDE, true);
    sb.allow_core_reach("question.convert_prompt");
    let _log = claude(&sb, &quick());
    let service = sb.serve();
    let id = delegate(&sb, &service);
    let t = wait_state(&sb, &service, &id, 1, "done");
    assert_eq!(t["executor"], "claude-code", "{t}");
    process_checks(&sb, &service, &id);
    drop(service);
    quiet(&sb);
}

#[test]
fn p1_to_p3_hold_after_a_codex_run() {
    let mut sb = setup(CODEX, true);
    sb.allow_core_reach("question.convert_prompt");
    codex(&sb);
    let service = sb.serve();
    let id = delegate(&sb, &service);
    let t = wait_state(&sb, &service, &id, 1, "done");
    assert_eq!(t["executor"], "codex", "{t}");
    process_checks(&sb, &service, &id);
    drop(service);
    quiet(&sb);
}
