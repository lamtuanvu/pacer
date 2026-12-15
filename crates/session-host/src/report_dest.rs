//! Where `pacer report` writes (`reportDestination` in `src/session/reports.ts`): the active
//! attempt's run directory, proven by the run-directory layout and the report token, or, for a
//! person, an explicit `--task` from their own CLI. The task record is read without opening the
//! store for writing: no file is created and nothing is migrated.
use crate::hook::{constant_time_nonempty_eq, js_truthy, report_run};
use pacer_sessions::reports::ReportSource;
use pacer_store::read_only::open_read_only;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

pub struct Destination {
    pub dir: PathBuf,
    pub source: ReportSource,
    pub attempt: u64,
    /// A line for stderr: the report went to the launch home, not `PACER_HOME`.
    pub note: Option<String>,
}

const USER_REFUSAL: &str = "user reports require an explicit --task from the user's own CLI; pacer report must run in the executor's launch environment for agent reports";

fn valid_task_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The task record in `home`, or `None` when the store or the task is absent.
fn read_task(home: &Path, id: &str) -> Option<Value> {
    let store = open_read_only(&home.join("state/tasks.db"))
        .ok()
        .flatten()?;
    let text: String = store
        .db
        .query_row("SELECT record FROM tasks WHERE id=?", [id], |r| r.get(0))
        .ok()?;
    serde_json::from_str(&text).ok()
}

pub fn report_destination(
    env: &HashMap<String, String>,
    pacer_home: &Path,
    id: Option<&str>,
    explicit_task: bool,
) -> Result<Destination, String> {
    let from_run = env.get("PACER_RUN_DIR");
    let inside_run = from_run.is_some();
    if !inside_run
        && (env.get("PACER_ROLE").is_some_and(|v| !v.is_empty())
            || env.contains_key("PACER_REPORT_TOKEN")
            || !explicit_task)
    {
        return Err(USER_REFUSAL.into());
    }
    let launch = from_run.map(|path| report_run(path)).transpose()?;
    let id = id
        .map(str::to_owned)
        .or_else(|| launch.as_ref().map(|l| l.id.clone()))
        .filter(|id| !id.is_empty())
        .ok_or("report requires --task or its launch environment")?;
    if !valid_task_id(&id) {
        return Err("invalid session task id".into());
    }
    if launch.as_ref().is_some_and(|l| l.id != id) {
        return Err("report task id does not match PACER_RUN_DIR's task directory; use the executor's launch environment".into());
    }
    let home = launch.as_ref().map_or(pacer_home, |l| l.home.as_path());
    let Some(task) = read_task(home, &id) else {
        return Err(if launch.is_some() {
            format!(
                "task {id} not found in the launch home derived from PACER_RUN_DIR; check the executor's launch environment"
            )
        } else {
            format!(
                "task {id} not found in PACER_HOME; pacer report must run in the executor's launch environment"
            )
        });
    };
    let state = task["state"].as_str().unwrap_or("");
    if state != "running" {
        return Err(format!(
            "task {id} is not running (state: {state}); report only for the active attempt"
        ));
    }
    let run = &task["run"];
    let local = run.is_object() && !js_truthy(&run["host"]);
    let no_local_run =
        || format!("task {id} has no active local run; report from its local executor");
    if !local {
        return Err(no_local_run());
    }
    let dir = run["dir"]
        .as_str()
        .and_then(|d| fs::canonicalize(d).ok())
        .ok_or_else(no_local_run)?;
    let attempt = run["attempt"]
        .as_u64()
        .or_else(|| run["attempt"].as_f64().map(|f| f as u64))
        .unwrap_or(0);
    if let Some(l) = &launch
        && (task["id"].as_str() != Some(l.id.as_str())
            || l.dir != dir
            || attempt.to_string() != l.attempt)
    {
        return Err("report attempt mismatch: PACER_RUN_DIR does not match the task's current attempt; use the current launch environment".into());
    }
    let meta: Value = fs::read(dir.join("interactive.json"))
        .map_err(|e| format!("failed to read interactive.json: {e}"))
        .and_then(|b| {
            serde_json::from_slice(&b).map_err(|e| format!("invalid interactive.json: {e}"))
        })?;
    if inside_run {
        let supplied = env
            .get("PACER_REPORT_TOKEN")
            .map(String::as_str)
            .unwrap_or("");
        let expected = meta["reportToken"].as_str().unwrap_or("");
        if !constant_time_nonempty_eq(supplied.as_bytes(), expected.as_bytes()) {
            return Err("PACER_REPORT_TOKEN mismatch or missing for this attempt; use the executor's launch token".into());
        }
    }
    let current = fs::canonicalize(pacer_home).unwrap_or_else(|_| pacer_home.to_path_buf());
    let note = launch
        .as_ref()
        .filter(|l| l.home != current)
        .map(|_| "pacer: PACER_HOME was ignored for this report; using the launch home from PACER_RUN_DIR".to_owned());
    Ok(Destination {
        dir,
        source: if inside_run {
            ReportSource::Agent
        } else {
            ReportSource::User
        },
        attempt,
        note,
    })
}
