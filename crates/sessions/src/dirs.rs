//! Read-only session directory resolution, compatible with `src/session/service.ts`,
//! `src/session/agents.ts` and `src/terminal/workspace.ts`.
#![allow(clippy::result_large_err)]
use crate::targets::valid_task_id;
use pacer_foundation::Ctx;
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// JS truthiness for `task.run.host` presence (`&&` semantics): null, false and
/// empty strings are falsy; everything else is truthy.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None => false,
        Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(_) => true,
    }
}

/// `Number.isSafeInteger(n) && n > 0` with the recording's upper bound.
fn safe_attempt(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&n)
}

fn format_attempt(n: f64) -> String {
    format!("{}", n as u64)
}

/// `sessionSocket(dir)` (`src/session/service.ts:54`).
pub fn session_socket(dir: &Path) -> PathBuf {
    match std::fs::read_to_string(dir.join("session.sock.path")) {
        Ok(path) => PathBuf::from(path.trim()),
        Err(_) => dir.join("session.sock"),
    }
}

/// `readTask(ctx, id)` (`src/tasks/store.ts:404`): `None` for a well-formed but
/// absent task, or for any id that is not a task id format.
fn read_task(ctx: &Ctx, id: &str) -> Result<Option<Value>, CoreError> {
    if !pacer_store::is_task_id(id) {
        return Ok(None);
    }
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    store.read(id).map_err(internal)
}

/// Highest numeric (`^\d+$`) attempt subdirectory under `root`; `None` when empty.
fn numeric_attempt_dir(root: &Path) -> Option<f64> {
    let entries = std::fs::read_dir(root).ok()?;
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.parse::<f64>().ok())
        })
        .fold(None, |acc, n| Some(acc.map_or(n, |m: f64| m.max(n))))
}

/// `sessionDirectory(ctx, id)` (`src/session/service.ts:55-59`).
pub fn session_directory(ctx: &Ctx, id: &str) -> Result<Option<PathBuf>, CoreError> {
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let Some(task) = read_task(ctx, id)? else {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    };
    let hosted = truthy(task.pointer("/run/host"));
    // The current run may alias its recorded run.dir. A remote run never mirrored here is not replays.
    if let Some(run_dir) = task
        .pointer("/run/dir")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
    {
        if hosted && !Path::new(run_dir).join("session.remote-full").exists() {
            return Ok(None);
        }
        return Ok(Some(PathBuf::from(run_dir)));
    }
    let root = ctx.pacer_home.join("runs").join(id);
    // `task.run?.attempt || Math.max(...d)`: a falsy attempt falls through to the max recorded.
    let n = task
        .pointer("/run/attempt")
        .and_then(Value::as_f64)
        .filter(|n| *n != 0.0)
        .or_else(|| numeric_attempt_dir(&root));
    let dir = n
        .filter(|n| safe_attempt(*n))
        .map(|n| root.join(format_attempt(n)));
    if let Some(dir) = &dir
        && hosted
        && !dir.join("session.remote-full").exists()
    {
        return Ok(None);
    }
    Ok(dir)
}

/// `sessionAttemptDirectory(ctx, id, attempt)` (`src/session/service.ts:103-111`).
pub fn session_attempt_directory(
    ctx: &Ctx,
    id: &str,
    attempt: u64,
) -> Result<Option<PathBuf>, CoreError> {
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let Some(task) = read_task(ctx, id)? else {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    };
    if attempt < 1 {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session attempt",
        ));
    }
    let run_attempt = task.pointer("/run/attempt").and_then(Value::as_f64);
    // `run?.dir && attempt === run.attempt ? run.dir : runs/<id>/<attempt>`
    let current_alias = task
        .pointer("/run/dir")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .filter(|_| run_attempt == Some(attempt as f64));
    let dir = current_alias.map(PathBuf::from).unwrap_or_else(|| {
        ctx.pacer_home
            .join("runs")
            .join(id)
            .join(attempt.to_string())
    });
    if truthy(task.pointer("/run/host"))
        && current_alias.is_some()
        && !dir.join("session.remote-full").exists()
    {
        return Ok(None);
    }
    Ok(Some(dir))
}

/// The run directory `pacer attach <id>` opens (`attachDirectory`, `src/session/attach.ts`): a
/// task's current attempt (or `attempt`), or a terminal's directory when `id` names a terminal
/// of this registry. It must hold a PTY recording.
pub fn attach_directory(ctx: &Ctx, id: &str, attempt: Option<u64>) -> Result<PathBuf, CoreError> {
    if attempt.is_none()
        && valid_terminal_id(id)
        && ctx.pacer_home.join("terminals").join(id).is_dir()
    {
        return terminal_directory(ctx, id);
    }
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let Some(task) = read_task(ctx, id)? else {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    };
    let root = ctx.pacer_home.join("runs").join(id);
    let run_attempt = task
        .pointer("/run/attempt")
        .and_then(Value::as_f64)
        .filter(|n| *n != 0.0);
    let n = attempt
        .map(|n| n as f64)
        .or(run_attempt)
        .or_else(|| numeric_attempt_dir(&root))
        .filter(|n| safe_attempt(*n))
        .ok_or_else(|| CoreError::new(Code::InvalidInput, "invalid session attempt"))?;
    let alias = task
        .pointer("/run/dir")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .filter(|_| attempt.is_none() || attempt.map(|a| a as f64) == run_attempt);
    let dir = alias
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(format_attempt(n)));
    if !dir.join("session.log").exists() && !dir.join("session.ckpt").exists() {
        return Err(CoreError::new(
            Code::InvalidInput,
            "This attempt has no PTY recording (enable execution.session: pty)",
        ));
    }
    Ok(dir)
}

/// `agentSessionDirectory(ctx, task, id, attempt)` (`src/session/agents.ts`).
pub fn agent_session_directory(
    ctx: &Ctx,
    task: &str,
    id: &str,
    attempt: Option<f64>,
) -> Result<PathBuf, CoreError> {
    if read_task(ctx, task)?.is_none() {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {task}"),
        ));
    }
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let conn = store.connection().map_err(internal)?;
    use rusqlite::OptionalExtension;
    let record: Option<String> = conn
        .query_row(
            "SELECT record FROM agent_sessions WHERE id=?1 AND task=?2",
            rusqlite::params![id, task],
            |row| row.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(record) = record else {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Agent session does not belong to this task",
        ));
    };
    let session: Value = serde_json::from_str(&record).map_err(internal)?;
    let stored_attempt = session["attempt"].as_f64().unwrap_or(0.0);
    let n = attempt.unwrap_or(stored_attempt);
    if !safe_attempt(n) || n > stored_attempt {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Unknown session attempt",
        ));
    }
    let id = session["id"]
        .as_str()
        .ok_or_else(|| internal("missing agent session id"))?;
    Ok(ctx
        .pacer_home
        .join("agent-sessions")
        .join(id)
        .join(format_attempt(n)))
}

/// `/^[0-9a-f-]{36}$/`: exactly 36 bytes, each a hex digit or hyphen.
fn valid_terminal_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// `terminalDirectory(ctx, id)` (`src/terminal/workspace.ts:222`).
pub fn terminal_directory(ctx: &Ctx, id: &str) -> Result<PathBuf, CoreError> {
    if !valid_terminal_id(id) {
        return Err(CoreError::new(Code::InvalidInput, "Invalid terminal ID"));
    }
    let dir = ctx.pacer_home.join("terminals").join(id);
    let record = match std::fs::read(dir.join("record.json")) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).map_err(|_| not_found())?,
        Err(_) => return Err(not_found()),
    };
    if record["id"].as_str() != Some(id) || record["state"].as_str() == Some("closed") {
        return Err(not_found());
    }
    Ok(dir)
}

fn not_found() -> CoreError {
    CoreError::new(Code::InvalidInput, "Terminal not found")
}

#[cfg(test)]
#[path = "dirs/tests.rs"]
mod tests;
