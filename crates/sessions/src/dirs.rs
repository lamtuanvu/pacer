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
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::collections::HashMap;

    fn ctx(home: &Path) -> Ctx {
        Ctx::with(
            home.to_path_buf(),
            home.to_path_buf(),
            HashMap::new(),
            1000.0,
        )
    }

    fn task_id() -> &'static str {
        "t-20261201-000000-abcd"
    }

    /// A minimal task record that satisfies `pacer_store`'s `valid()` footer.
    fn valid_task(id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "createdAt": 1000.0,
            "attempts": [],
            "state": "running",
            "brief": { "repo": "acme/demo" },
            "rev": 1,
        })
    }

    #[test]
    fn attach_directory_finds_the_attempt_or_terminal_with_a_recording() {
        let home = tempfile::tempdir().unwrap();
        let c = ctx(home.path());
        let id = task_id();
        let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
        let mut task = valid_task(id);
        task["run"] = serde_json::json!({"attempt": 2});
        store.insert(&task, 1000.0).unwrap();
        let second = home.path().join("runs").join(id).join("2");
        std::fs::create_dir_all(&second).unwrap();
        let none = attach_directory(&c, id, None).unwrap_err();
        assert!(
            none.message.contains("no PTY recording"),
            "{}",
            none.message
        );
        std::fs::write(second.join("session.log"), b"").unwrap();
        assert_eq!(attach_directory(&c, id, None).unwrap(), second);
        let first = home.path().join("runs").join(id).join("1");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::write(first.join("session.ckpt"), b"{}").unwrap();
        assert_eq!(attach_directory(&c, id, Some(1)).unwrap(), first);
        let unknown = attach_directory(&c, "t-20261201-000000-ffff", None).unwrap_err();
        assert_eq!(unknown.code, Code::UnknownTask);

        let terminal = "33333333-3333-4333-8333-333333333333";
        let dir = home.path().join("terminals").join(terminal);
        std::fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({"id": terminal, "state": "running"});
        std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
        assert_eq!(attach_directory(&c, terminal, None).unwrap(), dir);
        let closed = serde_json::json!({"id": terminal, "state": "closed"});
        std::fs::write(dir.join("record.json"), closed.to_string()).unwrap();
        assert!(attach_directory(&c, terminal, None).is_err());
    }

    #[test]
    fn session_socket_uses_session_sock_path_when_present() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("session.sock.path"), "/short/path.sock").unwrap();
        assert_eq!(
            session_socket(dir.path()),
            PathBuf::from("/short/path.sock")
        );
    }

    #[test]
    fn session_socket_defaults_to_session_sock() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(session_socket(dir.path()), dir.path().join("session.sock"));
    }

    #[test]
    fn session_socket_trims_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("session.sock.path"), "  /a/b.sock \n").unwrap();
        assert_eq!(session_socket(dir.path()), PathBuf::from("/a/b.sock"));
    }

    #[test]
    fn safe_attempt_rejects_non_positive_and_fractional() {
        assert!(!safe_attempt(-1.0));
        assert!(!safe_attempt(0.0));
        assert!(!safe_attempt(1.5));
        assert!(!safe_attempt(f64::INFINITY));
        assert!(!safe_attempt(9_007_199_254_740_992.0));
        assert!(safe_attempt(1.0));
        assert!(safe_attempt(9_007_199_254_740_991.0));
    }

    #[test]
    fn truthy_matches_js_boolean_coercion() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&Value::Null)));
        assert!(!truthy(Some(&Value::Bool(false))));
        assert!(!truthy(Some(&Value::String(String::new()))));
        assert!(!truthy(Some(&Value::Number(0.into()))));
        assert!(truthy(Some(&Value::Bool(true))));
        assert!(truthy(Some(&Value::String("x".into()))));
        assert!(truthy(Some(&Value::Number(1.into()))));
        assert!(truthy(Some(&Value::Array(vec![]))));
    }

    #[test]
    fn valid_terminal_id_requires_36_hex_hyphen_bytes() {
        let good = "12345678-1234-1234-1234-123456789abc";
        assert!(valid_terminal_id(good));
        assert!(!valid_terminal_id(""));
        assert!(!valid_terminal_id("short"));
        assert!(!valid_terminal_id(&format!("{good}z")));
    }

    #[test]
    fn numeric_attempt_dir_picks_the_highest_numeric_subdir() {
        let root = tempfile::tempdir().unwrap();
        for name in ["3", "10", "2", "not-a-number"] {
            std::fs::create_dir_all(root.path().join(name)).unwrap();
        }
        assert_eq!(numeric_attempt_dir(root.path()), Some(10.0));
    }

    #[test]
    fn numeric_attempt_dir_is_none_when_empty() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(numeric_attempt_dir(root.path()), None);
    }

    #[test]
    fn terminal_directory_rejects_non_hex_hyphen_id() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            terminal_directory(&ctx(home.path()), "not-an-id").map_err(|_| 0),
            Err(0)
        );
    }

    #[test]
    fn terminal_directory_finds_valid_open_record() {
        let home = tempfile::tempdir().unwrap();
        let id = "12345678-1234-1234-1234-123456789abc";
        let dir = home.path().join("terminals").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({ "id": id, "state": "open" });
        std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
        assert_eq!(terminal_directory(&ctx(home.path()), id).unwrap(), dir);
    }

    #[test]
    fn terminal_directory_returns_not_found_for_closed_record() {
        let home = tempfile::tempdir().unwrap();
        let id = "12345678-1234-1234-1234-123456789abc";
        let dir = home.path().join("terminals").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({ "id": id, "state": "closed" });
        std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
        assert!(terminal_directory(&ctx(home.path()), id).is_err());
    }

    #[test]
    fn session_directory_uses_run_dir_alias() {
        let home = tempfile::tempdir().unwrap();
        let run_dir = tempfile::tempdir().unwrap();
        std::fs::write(run_dir.path().join("session.remote-full"), "").unwrap();
        let id = task_id();
        let mut task = valid_task(id);
        task["run"] = serde_json::json!({ "dir": run_dir.path(), "host": "h1" });
        let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
        store.insert(&task, 1000.0).unwrap();
        assert_eq!(
            session_directory(&ctx(home.path()), id).unwrap(),
            Some(run_dir.path().to_path_buf())
        );
    }

    #[test]
    fn session_directory_is_none_without_run_dir_or_attempt() {
        let home = tempfile::tempdir().unwrap();
        let id = task_id();
        let task = valid_task(id);
        let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
        store.insert(&task, 1000.0).unwrap();
        assert_eq!(session_directory(&ctx(home.path()), id).unwrap(), None);
    }
}
