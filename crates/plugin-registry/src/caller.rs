//! Who is calling a plugin tool or command, derived by the service and never from a request
//! field (plugin protocol 1.13.0, ADR 0016 section 3).
//!
//! - a live work grant (`pwg_`) is an executor, of the grant's own task and its folder;
//! - the app, or the local person's own session, is the user;
//! - any other authenticated local caller is a planner, the least trusted of the rest.
//!
//! Run grants (orchestrators), assistant grants and enforcement tokens are refused, as is any
//! bearer that is not a work grant. The front door puts the bearer of a scoped request in
//! [`BEARER_ENV`] (it removes any value the request or service environment held); nothing
//! else in the environment names a caller.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Set by the front door to the scoped bearer of this request, or absent.
pub const BEARER_ENV: &str = "PACER_INTERNAL_PLUGIN_BEARER";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginCaller {
    User,
    Planner,
    Executor {
        task_id: String,
        workdir: String,
        /// The worktree pacer made for the task; `None` when it works in a folder it did not make.
        worktree: Option<String>,
        repo: Option<String>,
        /// The task runs on another machine, so its folder means nothing here.
        remote: bool,
    },
}

impl PluginCaller {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Planner => "planner",
            Self::Executor { .. } => "executor",
        }
    }

    /// The `caller` the plugin is told.
    pub fn wire(&self) -> Value {
        match self {
            Self::User => json!({"kind": "user"}),
            Self::Planner => json!({"kind": "planner"}),
            Self::Executor {
                task_id,
                workdir,
                repo,
                ..
            } => {
                let mut v = json!({"kind": "executor", "taskId": task_id, "workdir": workdir});
                if let Some(repo) = repo {
                    v["repo"] = json!(repo);
                }
                v
            }
        }
    }
}

fn refuse(message: &str) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

fn is_work_grant(token: &str) -> bool {
    token.len() == 68
        && token.starts_with("pwg_")
        && token[4..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The caller of this request.
pub fn resolve(ctx: &Ctx) -> Result<PluginCaller, CoreError> {
    match ctx
        .env
        .get(BEARER_ENV)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
    {
        Some(token) if token.starts_with("prg_") => Err(refuse(
            "Orchestrator turns cannot call plugin tools or commands",
        )),
        Some(token) if token.starts_with("pwg_") => executor(ctx, token),
        Some(_) => Err(refuse(
            "This credential cannot call plugin tools or commands",
        )),
        None => Ok(if pacer_messaging_ops::msg_ops::is_human_caller(ctx) {
            PluginCaller::User
        } else {
            PluginCaller::Planner
        }),
    }
}

fn expired() -> CoreError {
    refuse("Expired or revoked work grant")
}

fn executor(ctx: &Ctx, token: &str) -> Result<PluginCaller, CoreError> {
    if !is_work_grant(token) {
        return Err(refuse("Invalid work grant"));
    }
    let db = ctx.pacer_home.join("state").join("tasks.db");
    let conn = open_read_only(&db).ok_or_else(expired)?;
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let row = conn
        .query_row(
            "SELECT task_id, attempt, expires, revoked, kind FROM work_grants WHERE hash = ?1",
            [&hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .map_err(|_| expired())?;
    let (task_id, attempt, expires, revoked, kind) = row;
    if kind.as_deref().is_some_and(|k| k != "work") || revoked != 0 || expires <= ctx.now {
        return Err(expired());
    }
    let record: Value = conn
        .query_row("SELECT record FROM tasks WHERE id = ?1", [&task_id], |r| {
            r.get::<_, String>(0)
        })
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(expired)?;
    let attempts = record["attempts"].as_array().map_or(0, Vec::len) as i64;
    if record["state"] != "running" || attempt != attempts + 1 {
        return Err(expired());
    }
    let workdir = record["worktree"]
        .as_str()
        .or_else(|| record["run"]["workdir"].as_str())
        .filter(|w| Path::new(w).is_absolute())
        .ok_or_else(|| refuse("This task has no local folder to call plugin tools from"))?;
    let repo = record["brief"]["repo"]
        .as_str()
        .filter(|r| Path::new(r).is_absolute())
        .map(str::to_owned);
    let remote = !record["run"]["host"].is_null()
        || !record["run"]["remoteWorktree"].is_null()
        || !record["runClaim"]["host"].is_null()
        || !record["remotePrepareIntent"].is_null();
    Ok(PluginCaller::Executor {
        task_id,
        workdir: workdir.to_owned(),
        worktree: record["worktree"].as_str().map(str::to_owned),
        repo,
        remote,
    })
}

fn open_read_only(path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(2000))
        .ok()?;
    Some(conn)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn ctx(home: &Path, bearer: Option<&str>, human: bool) -> Ctx {
        let mut ctx = Ctx::with(
            home.to_path_buf(),
            home.join(".pacer"),
            Default::default(),
            1000.0,
        );
        if let Some(b) = bearer {
            ctx.env.insert(BEARER_ENV.into(), b.into());
        }
        if human {
            ctx.env.insert(
                pacer_messaging_ops::msg_ops::CALLER_AUTH_ENV.into(),
                "app".into(),
            );
        }
        ctx
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seed(
        home: &Path,
        token: &str,
        state: &str,
        attempt: i64,
        expires: f64,
        revoked: i64,
        kind: Option<&str>,
        record: Value,
    ) {
        let state_dir = home.join(".pacer/state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let conn = Connection::open(state_dir.join("tasks.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER, expires REAL, revoked INTEGER DEFAULT 0, kind TEXT, conversation_id TEXT);
             CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY, record TEXT NOT NULL);",
        )
        .unwrap();
        let mut record = record;
        record["state"] = json!(state);
        conn.execute(
            "INSERT OR REPLACE INTO work_grants(hash,task_id,attempt,expires,revoked,kind) VALUES(?1,'t-1',?2,?3,?4,?5)",
            rusqlite::params![format!("{:x}", Sha256::digest(token.as_bytes())), attempt, expires, revoked, kind],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO tasks(id, record) VALUES('t-1', ?1)",
            [record.to_string()],
        )
        .unwrap();
    }

    fn token() -> String {
        format!("pwg_{}", "a".repeat(64))
    }

    #[test]
    fn the_app_is_the_user_and_other_callers_are_planners() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve(&ctx(dir.path(), None, true)).unwrap(),
            PluginCaller::User
        );
        assert_eq!(
            resolve(&ctx(dir.path(), None, false)).unwrap(),
            PluginCaller::Planner
        );
    }

    #[test]
    fn other_grants_and_tokens_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for t in [
            format!("prg_{}", "a".repeat(64)),
            format!("pag_{}", "a".repeat(64)),
            format!("pet_{}", "a".repeat(64)),
            "junk".into(),
        ] {
            let e = resolve(&ctx(dir.path(), Some(&t), true)).unwrap_err();
            assert_eq!(e.code, Code::NotAllowed, "{t}");
        }
    }

    #[test]
    fn a_live_work_grant_is_the_tasks_executor() {
        let dir = tempfile::tempdir().unwrap();
        let t = token();
        seed(
            dir.path(),
            &t,
            "running",
            1,
            5000.0,
            0,
            None,
            json!({"attempts": [], "worktree": "/w/t-1", "brief": {"repo": "/w/repo"}}),
        );
        let c = resolve(&ctx(dir.path(), Some(&t), true)).unwrap();
        assert_eq!(
            c.wire(),
            json!({"kind": "executor", "taskId": "t-1", "workdir": "/w/t-1", "repo": "/w/repo"})
        );
    }

    #[test]
    fn a_dead_work_grant_never_downgrades() {
        let dir = tempfile::tempdir().unwrap();
        let t = token();
        let rec = json!({"attempts": [], "worktree": "/w/t-1", "brief": {}});
        for (state, attempt, expires, revoked, kind) in [
            ("done", 1, 5000.0, 0, None),
            ("running", 2, 5000.0, 0, None),
            ("running", 1, 500.0, 0, None),
            ("running", 1, 5000.0, 1, None),
            ("running", 1, 5000.0, 0, Some("assistant")),
        ] {
            seed(
                dir.path(),
                &t,
                state,
                attempt,
                expires,
                revoked,
                kind,
                rec.clone(),
            );
            let e = resolve(&ctx(dir.path(), Some(&t), true)).unwrap_err();
            assert_eq!(
                e.code,
                Code::NotAllowed,
                "{state} {attempt} {expires} {revoked} {kind:?}"
            );
        }
        let unknown = format!("pwg_{}", "b".repeat(64));
        assert_eq!(
            resolve(&ctx(dir.path(), Some(&unknown), true))
                .unwrap_err()
                .code,
            Code::NotAllowed
        );
    }
}
