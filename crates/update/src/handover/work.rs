//! The running-work report (`runningWork` in `src/service/running-work.ts`): running tasks and
//! live session hosts, with runner and host versions only, never paths.
use crate::check::{compare_versions, is_version};
use pacer_foundation::Ctx;
use pacer_sessions::{
    agents::{active_agent_sessions, pending_agent_checks},
    run::read_run,
    version::{SESSION_PROTOCOL, host_older, host_supported, read_session_version},
};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningTask {
    pub task_id: String,
    pub runner_pacer: Option<String>,
    pub older: bool,
    /// Run by a TypeScript-era runner (`pacer _run`, `run.sh`): nothing hands it over; it
    /// finishes on the code it started with.
    pub finish_on_old_code: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningSession {
    pub kind: &'static str,
    pub id: String,
    pub pacer: Option<String>,
    pub older: bool,
    pub reopen_to_update: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningWork {
    pub pacer: String,
    pub tasks: Vec<RunningTask>,
    pub sessions: Vec<RunningSession>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub tasks: usize,
    pub sessions: usize,
    pub older_runners: usize,
    pub older_sessions: usize,
    pub reopen_to_update: usize,
}

impl RunningWork {
    pub fn counts(&self) -> Counts {
        Counts {
            tasks: self.tasks.len(),
            sessions: self.sessions.len(),
            older_runners: self.tasks.iter().filter(|t| t.older).count(),
            older_sessions: self.sessions.iter().filter(|s| s.older).count(),
            reopen_to_update: self.sessions.iter().filter(|s| s.reopen_to_update).count(),
        }
    }

    /// The `service.work` reply.
    pub fn to_json(&self) -> Value {
        let c = self.counts();
        let tasks: Vec<Value> = self
            .tasks
            .iter()
            .map(|t| {
                let mut row = json!({"task_id": t.task_id, "runner_pacer": t.runner_pacer,
                    "older": t.older});
                if t.finish_on_old_code {
                    row["finish_on_old_code"] = json!(true);
                }
                row
            })
            .collect();
        let sessions: Vec<Value> = self
            .sessions
            .iter()
            .map(|s| {
                json!({"kind": s.kind, "id": s.id, "pacer": s.pacer, "older": s.older,
                    "reopen_to_update": s.reopen_to_update})
            })
            .collect();
        json!({"pacer": self.pacer, "tasks": tasks, "sessions": sessions,
            "counts": {"tasks": c.tasks, "sessions": c.sessions, "older_runners": c.older_runners,
                "older_sessions": c.older_sessions, "reopen_to_update": c.reopen_to_update}})
    }
}

/// `older` in running-work.ts: an unknown or unparsable version counts as older.
fn older(version: Option<&str>, current: &str) -> bool {
    match version {
        Some(v) if is_version(v) && is_version(current) => compare_versions(v, current) < 0,
        _ => true,
    }
}

/// `hostVersionView`: the host's pacer version, whether it is older, and whether this
/// service still speaks its protocol.
fn host_view(dir: &Path, current: &str) -> (Option<String>, bool, bool) {
    let host = read_session_version(dir);
    (
        host.as_ref().map(|h| h.pacer.clone()),
        host_older(host.as_ref(), current),
        host_supported(host.as_ref(), current, SESSION_PROTOCOL),
    )
}

/// `liveWorkerOwned` in `src/exec/live.ts`.
fn live_worker_owned(task: &Value, lookup: &mut dyn FnMut(&str) -> Option<Value>) -> bool {
    if task["live"].is_null() {
        return false;
    }
    match task["state"].as_str() {
        Some("running" | "queued") => return true,
        Some("needs_input") => {}
        _ => return false,
    }
    let truthy = |v: &Value| !matches!(v, Value::Null | Value::Bool(false));
    if truthy(&task["review"]) || truthy(&task["dismissed"]) || truthy(&task["resolved"]) {
        return false;
    }
    if let Some(retry) = task["retriedBy"].as_str() {
        return lookup(retry)
            .is_some_and(|t| matches!(t["state"].as_str(), Some("queued" | "running")));
    }
    task["question"].is_object() && task["question"].get("answer").is_none()
}

/// A task run by the TypeScript runner: it has a runner process (`runnerPid`, which the native
/// path never writes, DROP7) or a run directory the native wrapper did not prepare.
fn typescript_era(task: &Value) -> bool {
    if !task["runnerPid"].is_null() {
        return true;
    }
    let local = task["run"]["host"].is_null();
    task["run"]["dir"]
        .as_str()
        .filter(|_| local)
        .map(Path::new)
        .is_some_and(|dir| {
            dir.is_dir()
                && !dir.join("launch.json").exists()
                && ["run.sh", "exit", "pid", "report.json"]
                    .iter()
                    .any(|f| dir.join(f).exists())
        })
}

/// The runner version of a task: recorded at spawn (`runnerPacer`), else the TypeScript
/// handover advertisement, else this service's for an attempt it is still preparing.
fn runner_version(task: &Value, current: &str, ts: bool) -> Option<String> {
    if let Some(v) = task["runnerPacer"].as_str() {
        return Some(v.to_owned());
    }
    if let Some(v) = task["handover"]["pacer"].as_str() {
        return Some(v.to_owned());
    }
    let spawned = !task["run"]["pid"].is_null();
    (!ts && !spawned).then(|| current.to_owned())
}

fn stored_tasks(ctx: &Ctx) -> Vec<Value> {
    if !ctx.pacer_home.join("state/tasks.db").is_file() {
        return Vec::new();
    }
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return Vec::new();
    };
    store
        .list(&TaskFilter {
            states: Some(&["running", "needs_input"]),
            ..Default::default()
        })
        .unwrap_or_default()
}

fn read_task(ctx: &Ctx, id: &str) -> Option<Value> {
    TaskStore::open(&ctx.pacer_home).ok()?.read(id).ok()?
}

/// `listTerminals` live entries: a stored, unclosed terminal whose state is `running` and whose
/// host still runs.
fn live_terminals(home: &Path) -> Vec<String> {
    let root = home.join("terminals");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut live: Vec<(f64, String)> = Vec::new();
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.len() != 36
            || !id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
        {
            continue;
        }
        let dir = root.join(&id);
        let Ok(bytes) = fs::read(dir.join("record.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if record["id"] != id.as_str() || record["state"] != "running" || !read_run(&dir).alive {
            continue;
        }
        live.push((record["createdAt"].as_f64().unwrap_or(0.0), id));
    }
    live.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    live.into_iter().map(|(_, id)| id).collect()
}

/// Running tasks and live session hosts, with versions only.
pub fn running_work(ctx: &Ctx, current: &str) -> RunningWork {
    let home = &ctx.pacer_home;
    let mut tasks: Vec<RunningTask> = Vec::new();
    let mut sessions: Vec<RunningSession> = Vec::new();
    for t in stored_tasks(ctx) {
        // workflow-root is synthetic; orchestrate stays visible (real capacity and work).
        if t["kind"] == "workflow-root" {
            continue;
        }
        if t["state"] == "needs_input" && !live_worker_owned(&t, &mut |id| read_task(ctx, id)) {
            continue;
        }
        let id = t["id"].as_str().unwrap_or("").to_owned();
        // The settled recorded-stop shape is omitted from tasks; its live host stays listed.
        if !pacer_admission::recorded_stop_pending(&t) {
            let ts = typescript_era(&t);
            let runner_pacer = runner_version(&t, current, ts);
            tasks.push(RunningTask {
                older: older(runner_pacer.as_deref(), current),
                task_id: id.clone(),
                runner_pacer,
                finish_on_old_code: ts,
            });
        }
        let dir = t["run"]["dir"]
            .as_str()
            .filter(|_| t["run"]["host"].is_null());
        if let Some(dir) = dir.map(Path::new)
            && dir.join("session.json").exists()
            && read_run(dir).alive
        {
            let (pacer, older, supported) = host_view(dir, current);
            sessions.push(RunningSession {
                kind: "task",
                id,
                pacer,
                older,
                reopen_to_update: !supported,
            });
        }
    }
    for check in pending_agent_checks(ctx).unwrap_or_default() {
        let dir = home
            .join("agent-checks")
            .join(&check.task)
            .join(check.generation.to_string());
        if read_run(&dir).alive && !tasks.iter().any(|t| t.task_id == check.task) {
            tasks.push(RunningTask {
                task_id: check.task.clone(),
                runner_pacer: Some(current.to_owned()),
                older: false,
                finish_on_old_code: false,
            });
        }
    }
    for session in active_agent_sessions(ctx) {
        let dir = home
            .join("agent-sessions")
            .join(&session.id)
            .join(session.attempt.to_string());
        if !read_run(&dir).alive {
            continue;
        }
        let (pacer, older, supported) = host_view(&dir, current);
        sessions.push(RunningSession {
            kind: "agent",
            id: session.id.clone(),
            pacer,
            older,
            reopen_to_update: !supported,
        });
    }
    for id in live_terminals(home) {
        let (pacer, older, supported) = host_view(&home.join("terminals").join(&id), current);
        sessions.push(RunningSession {
            kind: "terminal",
            id,
            pacer,
            older,
            reopen_to_update: !supported,
        });
    }
    RunningWork {
        pacer: current.to_owned(),
        tasks,
        sessions,
    }
}

/// Phases of a desktop update record that may still roll back (`OPEN_TRANSACTION_PHASES`).
const OPEN_PHASES: [&str; 5] = [
    "reserved",
    "installing",
    "verifying",
    "rolling-back",
    "recovery-failed",
];

/// `desktopTransactionOpen` in `src/update/desktop/store.ts`: true while any desktop update
/// record is in a phase that may still roll back. An unreadable, foreign or malformed record
/// counts as open (conservative); a missing directory means none.
pub(crate) fn desktop_transaction_open(home: &Path) -> bool {
    let dir = home.join("desktop-updates");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    let uid = nix::unistd::Uid::current().as_raw();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        // `assertIdentifier`: other names are not update records.
        let valid = (1..=128).contains(&id.len())
            && id.as_bytes()[0].is_ascii_alphanumeric()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
            continue;
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(dir.join(&name));
        let Ok(file) = file else {
            return true;
        };
        let private = file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.mode() & 0o077 == 0 && m.uid() == uid);
        if !private {
            return true;
        }
        let record: Option<Value> = std::io::read_to_string(file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        match record.as_ref().and_then(|r| r["phase"].as_str()) {
            Some(phase) if OPEN_PHASES.contains(&phase) => return true,
            Some(_) => {}
            None => return true,
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "work/tests.rs"]
mod tests;
