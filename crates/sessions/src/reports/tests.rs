//! Port of `test/session-agent-reporting.test.ts` focusing on the report byte
//! contracts in `reports.rs`: event → status mapping, `events.jsonl` line
//! shape, 0600 file modes, `report_destination` refusals and held reports.
//!
//! Deterministic: no machine-specific paths; every run lives in `tempdir`.

use super::*;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A valid task id (`t-YYYYMMDD-HHMMSS-XXXX`), unique per call so two runs
/// never share an id (the TS store generates a fresh id per task).
fn task_id() -> String {
    let n = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("t-20261030-091103-{:04x}", n & 0xffff)
}

fn tmp_dir() -> PathBuf {
    tempfile::tempdir().unwrap().into_path()
}

fn mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0)
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn write_task(home: &Path, id: &str, mutate: impl FnOnce(&mut Value)) {
    let path = home.join("tasks").join(format!("{id}.json"));
    let mut task = serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    mutate(&mut task);
    fs::write(&path, task.to_string()).unwrap();
}

fn read_report_status(dir: &Path) -> String {
    read_report(dir).map(|r| r.status).unwrap_or_default()
}

struct ReportingRun {
    ctx: Ctx,
    home: PathBuf,
    dir: PathBuf,
    id: String,
}

/// Mirrors `reportingRun()` in `test/session-agent-reporting.test.ts`: a
/// running task with a local run bound to `PACER_RUN_DIR` and an owned token.
fn reporting_run() -> ReportingRun {
    let home = tmp_dir();
    let id = task_id();
    let dir = home.join("runs").join(&id).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("interactive.json"), json!({"reportToken": "owned-token"}).to_string()).unwrap();
    let tasks = home.join("tasks");
    fs::create_dir_all(&tasks).unwrap();
    let repo = tmp_dir();
    fs::write(
        tasks.join(format!("{id}.json")),
        json!({
            "id": id,
            "state": "running",
            "attemptStartedAt": 0.0,
            "run": {
                "dir": dir,
                "attempt": 1,
                "executor": "codex",
                "startedAt": 0.0,
                "mode": "current",
                "workdir": repo,
                "logFile": dir.join("log"),
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut env = HashMap::new();
    env.insert("PACER_PORT".to_string(), String::new());
    env.insert("PACER_ROLE".to_string(), "executor".to_string());
    env.insert("PACER_HOME".to_string(), home.display().to_string());
    env.insert("PACER_RUN_DIR".to_string(), dir.display().to_string());
    env.insert("PACER_REPORT_TOKEN".to_string(), "owned-token".to_string());
    let ctx = Ctx {
        home: home.clone(),
        pacer_home: home.clone(),
        env,
        now: 0.0,
    };
    ReportingRun { ctx, home, dir, id }
}

fn completion(ctx: &Ctx, id: Option<&str>) -> (i32, String, String) {
    let mut args: Vec<String> = Vec::new();
    if let Some(id) = id {
        args.push("--task".into());
        args.push(id.into());
    }
    args.extend([
        "--outcome".into(),
        "done".into(),
        "--summary".into(),
        "Finished and checked".into(),
    ]);
    report_command(&args, ctx)
}

/// Mirror `completion(...)` but refuse the report and return only its error.
fn refused(ctx: &Ctx, id: Option<&str>) -> String {
    let (code, _, err) = completion(ctx, id);
    assert_eq!(code, 2, "expected refusal");
    err
}

fn assert_events(dir: &Path, expected: &[(&str, &str)]) {
    let bytes = fs::read(dir.join("events.jsonl")).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), expected.len(), "events lines: {text:?}");
    for (i, (event, status)) in expected.iter().enumerate() {
        let row: Value = serde_json::from_str(lines[i]).unwrap();
        assert_eq!(row["event"], *event, "line {i}");
        assert_eq!(row["status"], *status, "line {i}");
        assert_eq!(row["at"], 0.0, "line {i}");
    }
}

fn conversation_dir() -> PathBuf {
    let d = tmp_dir();
    let dir = d.join("conv");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("interactive.json"),
        json!({"interactionMode": "conversation", "reportToken": "x"}).to_string(),
    )
    .unwrap();
    dir
}

#[test]
fn agent_hook_event_status_mapping() {
    let dir = conversation_dir();
    // A plain tool event keeps the run "running".
    agent_hook(&dir, &json!({"hook_event_name": "PreToolUse", "tool_name": "ReadFile"}), 0.0);
    assert_eq!(read_report_status(&dir), "running");
    // A permission request parks the run on "needs-input".
    agent_hook(&dir, &json!({"hook_event_name": "PermissionRequest", "message": "need input"}), 0.0);
    assert_eq!(read_report_status(&dir), "needs-input");
    // Stop ends the turn.
    agent_hook(&dir, &json!({"hook_event_name": "Stop"}), 0.0);
    assert_eq!(read_report_status(&dir), "turn-ended");
    assert_events(
        &dir,
        &[
            ("PreToolUse", "running"),
            ("PermissionRequest", "needs-input"),
            ("Stop", "turn-ended"),
        ],
    );
}

#[test]
fn agent_hook_post_tool_use_then_stop_keeps_turn() {
    let dir = conversation_dir();
    agent_hook(&dir, &json!({"hook_event_name": "PostToolUse"}), 0.0);
    assert_eq!(read_report_status(&dir), "running");
    agent_hook(&dir, &json!({"hook_event_name": "Stop"}), 0.0);
    assert_eq!(read_report_status(&dir), "turn-ended");
    // A new user turn resubmits work.
    agent_hook(&dir, &json!({"hook_event_name": "UserPromptSubmit"}), 0.0);
    assert_eq!(read_report_status(&dir), "running");
    assert_events(
        &dir,
        &[
            ("PostToolUse", "running"),
            ("Stop", "turn-ended"),
            ("UserPromptSubmit", "running"),
        ],
    );
}

#[cfg(unix)]
#[test]
fn report_files_are_0600() {
    let home = tmp_dir();
    let dir = home.join("runs").join(task_id()).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("interactive.json"), json!({"reportToken": "owned-token"}).to_string()).unwrap();
    write_report(&dir, "running", "Agent is working", None, 0.0).unwrap();
    write_report(&dir, "done", "Finished and checked", Some("agent"), 0.0).unwrap();
    write_held_report(&dir, "done", "Finished and checked", 1, 0.0);
    agent_hook(&dir, &json!({"hook_event_name": "PostToolUse"}), 0.0);
    for name in ["report.json", "session-status.json", "held-report.json", "events.jsonl"] {
        let p = dir.join(name);
        assert!(p.exists(), "{name} exists");
        assert_eq!(mode(&p), 0o600, "{name} mode");
    }
}

#[test]
fn explicit_completion_binds_to_attempt_and_survives_hook_overwrites() {
    let ReportingRun { ctx, dir, .. } = reporting_run();
    // A conversation's session-status.json is owned by the hooks.
    fs::write(
        dir.join("interactive.json"),
        json!({"reportToken": "owned-token", "interactionMode": "conversation"}).to_string(),
    )
    .unwrap();
    let (code, _, _) = completion(&ctx, None);
    assert_eq!(code, 0);
    let held = read_held_report(&dir, Some(1)).expect("held for attempt 1");
    assert_eq!(held.status, "done");
    assert_eq!(held.summary, "Finished and checked");
    assert!(read_held_report(&dir, Some(2)).is_none());
    // Claude/Codex hooks rewrite session-status.json while the user keeps working.
    agent_hook(&dir, &json!({"hook_event_name": "PostToolUse"}), 0.0);
    agent_hook(&dir, &json!({"hook_event_name": "Stop"}), 0.0);
    assert_eq!(read_report_status(&dir), "turn-ended");
    assert_eq!(read_held_report(&dir, Some(1)).expect("held").status, "done");
    // A new user turn invalidates the previous completion.
    agent_hook(&dir, &json!({"hook_event_name": "UserPromptSubmit"}), 0.0);
    assert!(read_held_report(&dir, Some(1)).is_none());
    // A new explicit report re-binds the current attempt.
    let (code, _, _) = completion(&ctx, None);
    assert_eq!(code, 0);
    assert_eq!(read_held_report(&dir, Some(1)).expect("held").status, "done");
    clear_held_report(&dir);
    assert!(read_held_report(&dir, Some(1)).is_none());
}

#[test]
fn report_destination_ignores_empty_overridden_home() {
    let ReportingRun { ctx, home, dir, id } = reporting_run();
    let empty = tmp_dir();
    let mut env = ctx.env.clone();
    env.insert("PACER_HOME".to_string(), empty.display().to_string());
    let overridden = Ctx { pacer_home: empty.clone(), env, ..ctx.clone() };
    let (code, _, err) = completion(&overridden, Some(&id));
    assert_eq!(code, 0);
    assert_eq!(
        err,
        "pacer: PACER_HOME was ignored for this report; using the launch home from PACER_RUN_DIR"
    );
    // The overridden (empty) home has no task, but the report landed in the run dir.
    assert!(read_task(&Ctx { pacer_home: empty, ..ctx.clone() }, &id).is_none());
    assert!(read_task(&Ctx { pacer_home: home, ..ctx.clone() }, &id).is_some());
    let report = read_report(&dir).expect("reported");
    assert_eq!(report.status, "done");
    assert_eq!(report.source.as_deref(), Some("agent"));
}

#[test]
fn report_rejects_bad_token() {
    for token in ["wrong", "other-token", "éwned-token", ""] {
        let ReportingRun { ctx, dir, .. } = reporting_run();
        let mut env = ctx.env.clone();
        env.insert("PACER_REPORT_TOKEN".to_string(), token.to_string());
        let overridden = Ctx { pacer_home: tmp_dir(), env, ..ctx.clone() };
        let err = refused(&overridden, None);
        assert!(
            err.contains("PACER_REPORT_TOKEN mismatch or missing for this attempt"),
            "token {token:?} -> {err}"
        );
        assert!(read_report(&dir).is_none(), "token {token:?}");
    }
    // Missing token entirely is also rejected.
    let ReportingRun { ctx, dir, .. } = reporting_run();
    let mut env = ctx.env.clone();
    env.remove("PACER_REPORT_TOKEN");
    let overridden = Ctx { pacer_home: tmp_dir(), env, ..ctx.clone() };
    let err = refused(&overridden, None);
    assert!(err.contains("PACER_REPORT_TOKEN mismatch or missing for this attempt"));
    assert!(read_report(&dir).is_none());
}

#[test]
fn report_explains_missing_task_in_launch_store() {
    let ReportingRun { ctx, id, dir, .. } = reporting_run();
    let foreign = tmp_dir().join("runs").join(&id).join("1");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("interactive.json"), json!({"reportToken": "owned-token"}).to_string()).unwrap();
    let mut env = ctx.env.clone();
    env.insert("PACER_RUN_DIR".to_string(), foreign.display().to_string());
    let err = refused(&Ctx { env, ..ctx.clone() }, None);
    assert!(
        err.contains("not found in the launch home derived from PACER_RUN_DIR"),
        "{err}"
    );
    assert!(read_report(&dir).is_none());
}

#[test]
fn report_explains_missing_user_launch_environment() {
    let ReportingRun { ctx, id, dir, .. } = reporting_run();
    // No PACER_RUN_DIR and an explicit --task still require the launch env.
    let err = refused(&Ctx { pacer_home: tmp_dir(), env: HashMap::new(), ..ctx.clone() }, Some(&id));
    assert!(
        err.contains("not found in PACER_HOME; pacer report must run in the executor's launch environment"),
        "{err}"
    );
    // PACER_ROLE alone (no run dir) is a user-report refusal.
    let mut env = HashMap::new();
    env.insert("PACER_ROLE".to_string(), "executor".to_string());
    let err = refused(&Ctx { env, ..ctx.clone() }, Some(&id));
    assert!(err.contains("must run in the executor's launch environment"), "{err}");
    assert!(read_report(&dir).is_none());
}

#[test]
fn report_explains_task_state() {
    for state in ["done", "failed", "queued"] {
        let ReportingRun { ctx, home, id, dir } = reporting_run();
        write_task(&home, &id, |t| t["state"] = json!(state));
        let err = refused(&ctx, None);
        assert!(
            err.contains(&format!("is not running (state: {state})")),
            "{err}"
        );
        assert!(read_report(&dir).is_none());
    }
}

#[test]
fn report_rejects_stale_attempt_number() {
    let ReportingRun { ctx, home, id, dir } = reporting_run();
    write_task(&home, &id, |t| t["run"]["attempt"] = json!(2));
    let err = refused(&ctx, None);
    assert!(err.contains("report attempt mismatch"), "{err}");
    assert!(read_report(&dir).is_none());
}

#[test]
fn report_rejects_stale_attempt_dir() {
    let ReportingRun { ctx, home, id, dir } = reporting_run();
    let next = home.join("runs").join(&id).join("2");
    fs::create_dir_all(&next).unwrap();
    fs::write(next.join("interactive.json"), json!({"reportToken": "owned-token"}).to_string()).unwrap();
    write_task(&home, &id, |t| {
        t["run"]["attempt"] = json!(2);
        t["run"]["dir"] = json!(next);
    });
    let err = refused(&ctx, None);
    assert!(err.contains("report attempt mismatch"), "{err}");
    assert!(read_report(&dir).is_none());
}

#[test]
fn report_requires_local_run() {
    let ReportingRun { ctx, home, id, dir } = reporting_run();
    write_task(&home, &id, |t| {
        t["run"]["host"] = json!("remote");
    });
    let err = refused(&ctx, None);
    assert!(
        err.contains("has no active local run; report from its local executor"),
        "{err}"
    );
    assert!(read_report(&dir).is_none());
}

#[test]
fn report_refuses_another_task_with_same_token() {
    let first = reporting_run();
    let second = reporting_run();
    let mut env = first.ctx.env.clone();
    env.insert("PACER_RUN_DIR".to_string(), second.dir.display().to_string());
    let ctx = Ctx { env, ..first.ctx.clone() };
    let err = refused(&ctx, Some(&first.id));
    assert!(
        err.contains("report task id does not match PACER_RUN_DIR's task directory"),
        "{err}"
    );
    assert!(read_report(&first.dir).is_none());
    assert!(read_report(&second.dir).is_none());
}

#[cfg(unix)]
#[test]
fn report_accepts_whole_directory_symlink_alias() {
    use std::os::unix::fs::symlink;
    let ReportingRun { ctx, dir, id, .. } = reporting_run();
    let alias = tmp_dir().join("launch-run");
    symlink(&dir, &alias).unwrap();
    let mut env = ctx.env.clone();
    env.insert("PACER_RUN_DIR".to_string(), alias.display().to_string());
    env.remove("PACER_HOME");
    let ctx = Ctx { env, ..ctx.clone() };
    let (code, _, _) = completion(&ctx, Some(&id));
    assert_eq!(code, 0);
    let report = read_report(&dir).expect("reported");
    assert_eq!(report.status, "done");
    assert_eq!(report.source.as_deref(), Some("agent"));
}

#[cfg(unix)]
#[test]
fn report_refuses_whole_directory_alias_to_other_task() {
    use std::os::unix::fs::symlink;
    let first = reporting_run();
    let second = reporting_run();
    fs::write(second.dir.join("interactive.json"), json!({"reportToken": "other-token"}).to_string()).unwrap();
    let alias = tmp_dir().join("launch-run");
    symlink(&second.dir, &alias).unwrap();
    let mut env = first.ctx.env.clone();
    env.insert("PACER_RUN_DIR".to_string(), alias.display().to_string());
    let ctx = Ctx { env, ..first.ctx.clone() };
    // Explicit with the other task's id mismatches the run dir's task.
    let err = refused(&ctx, Some(&first.id));
    assert!(
        err.contains("report task id does not match PACER_RUN_DIR's task directory"),
        "{err}"
    );
    // Implicit runs for the aliased task but with the wrong token.
    let err = refused(&ctx, None);
    assert!(err.contains("PACER_REPORT_TOKEN mismatch or missing for this attempt"), "{err}");
    assert!(read_report(&first.dir).is_none());
    assert!(read_report(&second.dir).is_none());
}

#[test]
fn report_refuses_forged_layout() {
    for suffix in [
        "outside",
        "runs/not-a-task/1",
        "runs/t-20261030-091103-abcd/0",
        "runs/t-20261030-091103-abcd/1/extra",
    ] {
        let ReportingRun { ctx, dir, .. } = reporting_run();
        let forged = tmp_dir().join(suffix);
        fs::create_dir_all(&forged).unwrap();
        fs::write(forged.join("interactive.json"), json!({"reportToken": "owned-token"}).to_string()).unwrap();
        let mut env = ctx.env.clone();
        env.insert("PACER_RUN_DIR".to_string(), forged.display().to_string());
        let err = refused(&Ctx { env, ..ctx.clone() }, None);
        assert!(err.contains("invalid PACER_RUN_DIR layout"), "suffix {suffix} -> {err}");
        assert!(read_report(&dir).is_none(), "suffix {suffix}");
    }
}

#[cfg(unix)]
#[test]
fn report_refuses_symlink_escape() {
    use std::os::unix::fs::symlink;
    for component in ["runs", "task", "attempt"] {
        let ReportingRun { ctx, home, id, dir } = reporting_run();
        let fhome = tmp_dir();
        let forged = if component == "runs" {
            symlink(home.join("runs"), fhome.join("runs")).unwrap();
            fhome.join("runs").join(&id).join("1")
        } else if component == "task" {
            fs::create_dir_all(fhome.join("runs")).unwrap();
            symlink(home.join("runs").join(&id), fhome.join("runs").join(&id)).unwrap();
            fhome.join("runs").join(&id).join("1")
        } else {
            fs::create_dir_all(fhome.join("runs").join(&id)).unwrap();
            symlink(&dir, fhome.join("runs").join(&id).join("1")).unwrap();
            fhome.join("runs").join(&id).join("1")
        };
        let mut env = ctx.env.clone();
        env.insert("PACER_RUN_DIR".to_string(), forged.display().to_string());
        env.insert("PACER_HOME".to_string(), fhome.display().to_string());
        let err = refused(&Ctx { env, pacer_home: fhome, ..ctx.clone() }, None);
        assert!(err.contains("invalid PACER_RUN_DIR layout"), "component {component} -> {err}");
        assert!(read_report(&dir).is_none(), "component {component}");
    }
}

#[test]
fn report_refuses_invalid_task_id() {
    // --task must be a safe short token; "report --task ../x" is refused.
    let ReportingRun { ctx, dir, .. } = reporting_run();
    let err = refused(&ctx, Some("../escape"));
    assert!(err.contains("invalid session task id"), "{err}");
    assert!(read_report(&dir).is_none());
}