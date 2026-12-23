//! Read-only agent session reservations (`src/session/agents-state.ts`, reads from `agents.ts`).
#![allow(clippy::result_large_err)]
use crate::run::{RunState, read_run};
use pacer_foundation::Ctx;
use pacer_foundation::api::{Code, CoreError};
use pacer_store::TaskStore;
use pacer_store::read_only::{ReadOnlyConnection, ReadOnlyError, open_read_only};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAgentSession {
    pub id: String,
    #[serde(rename = "task_id")]
    pub task_id: String,
    pub ordinal: u64,
    pub executor: String,
    pub request: String,
    pub cwd: PathBuf,
    #[serde(rename = "createdAt")]
    pub created_at: f64,
    pub rev: u64,
    pub attempt: u64,
    #[serde(rename = "nativeId", default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
    pub state: String,
    #[serde(default)]
    pub attempts: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(
        rename = "accountKey",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Value>,
}

fn conflict(message: &str) -> CoreError {
    CoreError::new(Code::Conflict, message)
}

pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    let x = canonical(a);
    let y = canonical(b);
    let sep = std::path::MAIN_SEPARATOR;
    x == y
        || x.starts_with(&y)
        || y.starts_with(&x)
        || x.as_os_str()
            .as_encoded_bytes()
            .starts_with(format!("{}{}", y.display(), sep).as_bytes())
        || y.as_os_str()
            .as_encoded_bytes()
            .starts_with(format!("{}{}", x.display(), sep).as_bytes())
}

fn open_store(pacer_home: &Path, strict: bool) -> Result<Option<ReadOnlyConnection>, CoreError> {
    let path = pacer_home.join("state/tasks.db");
    match open_read_only(&path) {
        Ok(open) => Ok(open),
        Err(ReadOnlyError::Open(_)) if strict => Err(conflict(
            "Session reservations are unavailable; retry before changing workspaces",
        )),
        Err(ReadOnlyError::Read(_)) if strict => {
            Err(conflict("Session reservations could not be read"))
        }
        Err(_) => Ok(None),
    }
}

fn with_session_store<T>(
    ctx: &Ctx,
    read: impl FnOnce(&ReadOnlyConnection) -> T,
) -> Result<T, CoreError> {
    let strict = false;
    let Some(conn) = open_store(&ctx.pacer_home, strict)? else {
        return Err(conflict("Session reservations could not be read"));
    };
    Ok(read(&conn))
}

fn parse_session(record: &str) -> Result<StoredAgentSession, CoreError> {
    serde_json::from_str(record).map_err(|_| conflict("Session reservations could not be read"))
}

fn rows(conn: &ReadOnlyConnection, sql: &str) -> Vec<String> {
    let Some(db) = Some(&conn.db) else {
        return Vec::new();
    };
    let mut stmt = match db.prepare(sql) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = match stmt.query_map([], |row| row.get::<_, String>(0)) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    rows.filter_map(Result::ok).collect()
}

fn revision_hash(sessions: &[StoredAgentSession]) -> String {
    let body: Vec<_> = sessions
        .iter()
        .map(|s| json!([s.id, s.rev, s.state]))
        .collect();
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_string(&body).unwrap_or_else(|_| "[]".into()))
    )
}

fn probe_sessions(
    ctx: &Ctx,
    sessions: &mut Vec<StoredAgentSession>,
) -> Vec<(StoredAgentSession, bool)> {
    let mut observed = Vec::new();
    sessions.retain(|session| {
        let dir = ctx
            .pacer_home
            .join("agent-sessions")
            .join(&session.id)
            .join(session.attempt.to_string());
        let run = read_run(&dir);
        let retain = run.exit.is_none() || session.state == "starting";
        if retain {
            observed.push((session.clone(), run.alive));
        }
        retain
    });
    observed
}

pub fn active_agent_sessions(ctx: &Ctx) -> Vec<StoredAgentSession> {
    with_session_store(ctx, |conn| {
        if !conn.tables.contains("agent_sessions") {
            return Vec::new();
        }
        let mut sessions: Vec<StoredAgentSession> =
            rows(conn, "SELECT record FROM agent_sessions ORDER BY id")
                .into_iter()
                .filter_map(|record| parse_session(&record).ok())
                .filter(|s| s.state != "ended")
                .collect();
        probe_sessions(ctx, &mut sessions)
            .into_iter()
            .filter(|(session, alive)| session.state == "starting" || *alive)
            .map(|(session, _)| session)
            .collect()
    })
    .unwrap_or_default()
}

pub fn agent_sessions_revision(ctx: &Ctx) -> String {
    with_session_store(ctx, |conn| {
        if !conn.tables.contains("agent_sessions") {
            return format!("{:x}", Sha256::digest("[]"));
        }
        let mut sessions: Vec<StoredAgentSession> =
            rows(conn, "SELECT record FROM agent_sessions ORDER BY id")
                .into_iter()
                .filter_map(|record| parse_session(&record).ok())
                .filter(|s| s.state != "ended")
                .collect();
        let base = revision_hash(&sessions);
        let live: Vec<_> = probe_sessions(ctx, &mut sessions)
            .into_iter()
            .map(|(s, alive)| json!([s.id, s.rev, s.state, alive]))
            .collect();
        if base == format!("{:x}", Sha256::digest("[]")) {
            return format!("{:x}", Sha256::digest("[]"));
        }
        format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_string(&json!([base, live])).unwrap_or_else(|_| "[]".into()),
            )
        )
    })
    .unwrap_or_else(|_| format!("{:x}", Sha256::digest("[]")))
}

/// The checkout a task holds, when it has one of its own or was told to work in place.
fn task_checkout(task: &Value) -> Option<&str> {
    let text = |pointer: &str| {
        task.pointer(pointer)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let own = text("/worktree")
        .or_else(|| text("/run/workdir"))
        .or_else(|| text("/result/worktree"));
    let in_place = ["/placement/mode", "/placement/requested"]
        .iter()
        .any(|pointer| text(pointer) == Some("current"));
    own.or_else(|| in_place.then(|| text("/brief/repo")).flatten())
}

pub fn agent_workspace_busy(ctx: &Ctx, path: &Path, except_task: Option<&str>) -> bool {
    if active_agent_sessions(ctx)
        .iter()
        .any(|s| except_task != Some(s.task_id.as_str()) && paths_overlap(&s.cwd, path))
    {
        return true;
    }
    let pending = pending_agent_checks(ctx);
    pending.iter().any(|check| {
        if check.task == except_task.unwrap_or("") {
            return false;
        }
        if let Some(ws) = &check.workspace {
            return paths_overlap(Path::new(ws), path);
        }
        let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
            return false;
        };
        store.read(&check.task).ok().flatten().is_some_and(|task| {
            let own = ["/worktree", "/run/workdir", "/brief/repo"]
                .iter()
                .find_map(|pointer| task.pointer(pointer).and_then(Value::as_str));
            own.is_some_and(|own| paths_overlap(Path::new(own), path))
        })
    })
}

pub fn workspace_busy(ctx: &Ctx, path: &Path, except_task: Option<&str>) -> bool {
    if agent_workspace_busy(ctx, path, except_task) {
        return true;
    }
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return false;
    };
    let states = ["queued", "running", "needs_input"];
    let tasks = store
        .list(&pacer_store::TaskFilter {
            states: Some(&states),
            ..Default::default()
        })
        .unwrap_or_default();
    tasks.iter().any(|task| {
        let id = task["id"].as_str().unwrap_or_default();
        if except_task == Some(id) {
            return false;
        }
        if task["state"].as_str() == Some("needs_input")
            && (!truthy(task.get("live")) || task.get("retriedBy").is_some())
        {
            return false;
        }
        task_checkout(task).is_some_and(|own| paths_overlap(Path::new(own), path))
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentCheck {
    pub task: String,
    pub generation: i64,
    pub verified: i64,
    pub checking: i64,
    pub workspace: Option<String>,
}

pub fn pending_agent_checks(ctx: &Ctx) -> Vec<AgentCheck> {
    with_session_store(ctx, |conn| {
        if !conn.tables.contains("agent_session_checks") {
            return Vec::new();
        }
        let sql = "SELECT task, generation, verified, checking, workspace FROM agent_session_checks WHERE generation>verified";
        let Some(db) = Some(&conn.db) else {
            return Vec::new();
        };
        let mut stmt = match db.prepare(sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map([], |row| {
            Ok(AgentCheck {
                task: row.get(0)?,
                generation: row.get(1)?,
                verified: row.get(2)?,
                checking: row.get(3)?,
                workspace: row.get(4)?,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.filter_map(Result::ok).collect()
    })
    .unwrap_or_default()
}

pub fn agent_checks_pending(ctx: &Ctx, task: &str) -> bool {
    pending_agent_checks(ctx).iter().any(|c| c.task == task)
}

pub fn add_agent_session_slots(ctx: &Ctx, mut used: Value, except_session: Option<&str>) -> Value {
    let Some(map) = used.as_object_mut() else {
        return used;
    };
    let mut local = map.get("local").and_then(Value::as_i64).unwrap_or(0);
    for session in active_agent_sessions(ctx) {
        if except_session == Some(session.id.as_str()) {
            continue;
        }
        local += 1;
        let by_executor = map
            .entry("byExecutor")
            .or_insert_with(|| json!({}))
            .as_object_mut();
        if let Some(by_executor) = by_executor {
            let n = by_executor
                .get(&session.executor)
                .and_then(Value::as_i64)
                .unwrap_or(0)
                + 1;
            by_executor.insert(session.executor.clone(), json!(n));
        }
    }
    if local > 0 {
        map.insert("local".into(), json!(local));
    }
    used
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

pub fn conversation_activity(run: &RunState) -> &'static str {
    if run.exit.is_some() || !run.alive {
        return "ended";
    }
    let status = run
        .report
        .as_ref()
        .and_then(|r| r.get("status"))
        .and_then(Value::as_str);
    match status {
        Some("needs-input") => "waiting",
        Some("turn-ended") | Some("done") | Some("failed") => "idle",
        Some("running") => "working",
        _ if run.last_output_at.is_none() => "starting",
        _ => "working",
    }
}

fn owner_task(ctx: &Ctx, task_id: &str, active_count: usize) -> Result<Value, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let Some(task) = store
        .read(task_id)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
    else {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {task_id}"),
        ));
    };
    let mut row = task.clone();
    if active_count > 0 {
        row["activeAgentSessions"] = json!(active_count);
    }
    Ok(row)
}

fn view_session(ctx: &Ctx, session: StoredAgentSession, owner: Option<Value>) -> Value {
    let dir = ctx
        .pacer_home
        .join("agent-sessions")
        .join(&session.id)
        .join(session.attempt.to_string());
    let run = read_run(&dir);
    let state = std::fs::read_to_string(dir.join("session.state"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or(json!({}));
    let mut native_id = session.native_id.clone();
    if let Ok(text) = std::fs::read_to_string(dir.join("agent-session-id")) {
        let id = text.trim();
        if !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            native_id = Some(id.to_owned());
        }
    }
    let live = run.alive;
    let status = if session.state == "running" && !live {
        "ended"
    } else {
        session.state.as_str()
    };
    let activity = if live {
        conversation_activity(&run)
    } else {
        "ended"
    };
    let cols = state["cols"].as_u64().unwrap_or(120);
    let rows_n = state["rows"].as_u64().unwrap_or(40);
    let controller = if live {
        state["controller"].as_str().map(str::to_owned)
    } else {
        None
    };
    let owner = owner.unwrap_or(Value::Null);
    let mut value = serde_json::to_value(&session).unwrap_or(json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("ownerTask".into(), owner);
        if let Some(native_id) = native_id {
            obj.insert("nativeId".into(), json!(native_id));
        }
        obj.insert("state".into(), json!(status));
        obj.insert("live".into(), json!(live));
        obj.insert("activity".into(), json!(activity));
        obj.insert("cols".into(), json!(cols));
        obj.insert("rows".into(), json!(rows_n));
        obj.insert("controller".into(), json!(controller));
        obj.insert(
            "attach".into(),
            json!({
                "ws": format!(
                    "/v3/tasks/{}/agent-sessions/{}/session?attempt={}",
                    session.task_id, session.id, session.attempt
                )
            }),
        );
    }
    value
}

pub fn list_agent_sessions(ctx: &Ctx, task_id: Option<&str>) -> Result<Vec<Value>, CoreError> {
    if ctx.env.get("PACER_ROLE").is_some_and(|r| r == "executor") {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Executor sessions cannot manage interactive agents",
        ));
    }
    if let Some(task) = task_id {
        let mut store = TaskStore::open(&ctx.pacer_home)
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
        if store
            .read(task)
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
            .is_none()
        {
            return Err(CoreError::new(
                Code::UnknownTask,
                format!("unknown task {task}"),
            ));
        }
    }
    let active = active_agent_sessions(ctx);
    let mut counts = HashSet::new();
    let mut count_map = std::collections::HashMap::new();
    for s in &active {
        *count_map.entry(s.task_id.clone()).or_insert(0) += 1;
    }
    let sql = if let Some(task) = task_id {
        format!(
            "SELECT record FROM agent_sessions WHERE task='{}' ORDER BY rowid",
            task.replace('\'', "''")
        )
    } else {
        "SELECT record FROM agent_sessions ORDER BY rowid DESC LIMIT 1000".into()
    };
    let mut sessions = std::collections::BTreeMap::new();
    if let Ok(Some(conn)) = open_store(&ctx.pacer_home, false) {
        for record in rows(&conn, &sql) {
            if let Ok(s) = parse_session(&record) {
                sessions.insert(s.id.clone(), s);
            }
        }
    }
    for s in active {
        if task_id.is_none() || task_id == Some(s.task_id.as_str()) {
            sessions.insert(s.id.clone(), s);
        }
    }
    let mut owners = std::collections::HashMap::new();
    Ok(sessions
        .into_values()
        .map(|s| {
            let owner = owners.entry(s.task_id.clone()).or_insert_with(|| {
                owner_task(
                    ctx,
                    &s.task_id,
                    count_map.get(&s.task_id).copied().unwrap_or(0),
                )
                .unwrap_or(Value::Null)
            });
            counts.insert(s.id.clone());
            view_session(ctx, s, Some(owner.clone()))
        })
        .collect())
}

pub fn get_agent_session(ctx: &Ctx, task_id: &str, id: &str) -> Result<Value, CoreError> {
    if ctx.env.get("PACER_ROLE").is_some_and(|r| r == "executor") {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Executor sessions cannot manage interactive agents",
        ));
    }
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    if store
        .read(task_id)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
        .is_none()
    {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {task_id}"),
        ));
    }
    let conn = open_store(&ctx.pacer_home, false)?
        .ok_or_else(|| conflict("Session reservations could not be read"))?;
    let sql = format!(
        "SELECT record FROM agent_sessions WHERE id='{}' AND task='{}'",
        id.replace('\'', "''"),
        task_id.replace('\'', "''")
    );
    let record = rows(&conn, &sql).into_iter().next().ok_or_else(|| {
        CoreError::new(
            Code::InvalidInput,
            "Agent session does not belong to this task",
        )
    })?;
    let session = parse_session(&record)?;
    let active = active_agent_sessions(ctx)
        .iter()
        .filter(|s| s.task_id == task_id)
        .count();
    let owner = owner_task(ctx, task_id, active)?;
    Ok(view_session(ctx, session, Some(owner)))
}
