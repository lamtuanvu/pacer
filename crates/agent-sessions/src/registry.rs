//! The `agent_sessions` rows and the run folder of each attempt.
use crate::{conflict, internal};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_sessions::{agents::StoredAgentSession, params::valid_session_id};
use pacer_store::TaskStore;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

/// Creates what is missing. A complete schema is only read: an operation that has nothing to write
/// yet must not wait for the database's one writer.
fn schema(db: &Connection) -> rusqlite::Result<()> {
    let complete: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='agent_session_revision_delete')",
        [],
        |r| r.get(0),
    )?;
    if complete {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_sessions (id TEXT PRIMARY KEY, task TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, record TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agent_session_revision(id INTEGER PRIMARY KEY CHECK(id=1),generation INTEGER NOT NULL);
INSERT OR IGNORE INTO agent_session_revision VALUES(1,0);",
    )?;
    for action in ["INSERT", "UPDATE", "DELETE"] {
        db.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS agent_session_revision_{} AFTER {action} ON agent_sessions BEGIN UPDATE agent_session_revision SET generation=generation+1 WHERE id=1; END",
            action.to_lowercase()
        ))?;
    }
    Ok(())
}

pub fn open(ctx: &Ctx) -> Result<TaskStore, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    schema(store.connection().map_err(internal)?).map_err(internal)?;
    Ok(store)
}

pub fn owner(store: &mut TaskStore, id: &str) -> Result<Value, CoreError> {
    let task = if pacer_store::is_task_id(id) {
        store.read(id).map_err(internal)?
    } else {
        None
    };
    task.ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))
}

pub fn parse(record: &str) -> Result<StoredAgentSession, CoreError> {
    serde_json::from_str(record).map_err(|_| conflict("Session reservations could not be read"))
}

pub fn stored(
    store: &mut TaskStore,
    task: &str,
    id: &str,
) -> Result<StoredAgentSession, CoreError> {
    owner(store, task)?;
    let record: Option<String> = store
        .connection()
        .map_err(internal)?
        .query_row(
            "SELECT record FROM agent_sessions WHERE id=? AND task=?",
            [id, task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    parse(&record.ok_or_else(|| {
        CoreError::new(
            Code::InvalidInput,
            "Agent session does not belong to this task",
        )
    })?)
}

pub fn save(store: &mut TaskStore, s: &StoredAgentSession) -> Result<(), CoreError> {
    let record = serde_json::to_string(s).map_err(internal)?;
    store
        .connection()
        .map_err(internal)?
        .execute(
            "UPDATE agent_sessions SET record=? WHERE id=? AND task=?",
            [&record, &s.id, &s.task_id],
        )
        .map(|_| ())
        .map_err(internal)
}

pub fn run_dir(ctx: &Ctx, s: &StoredAgentSession) -> PathBuf {
    ctx.pacer_home
        .join("agent-sessions")
        .join(&s.id)
        .join(s.attempt.to_string())
}

pub fn private_dir(dir: &Path) -> Result<(), CoreError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(internal)
}

/// The current attempt's entry, with only what is known of it.
fn attempt(s: &StoredAgentSession) -> Value {
    let mut entry = json!({"number": s.attempt, "state": s.state});
    if let Some(id) = &s.native_id {
        entry["nativeId"] = json!(id);
    }
    if let Some(error) = &s.error {
        entry["error"] = json!(error);
    }
    entry
}

pub fn note_attempt(s: &mut StoredAgentSession) {
    let entry = attempt(s);
    match s.attempts.last_mut() {
        Some(last) if last["number"] == s.attempt => *last = entry,
        _ => s.attempts.push(entry),
    }
}

/// The identity the agent reported, else the one it was started with.
pub fn native_id(ctx: &Ctx, s: &StoredAgentSession) -> Option<String> {
    std::fs::read_to_string(run_dir(ctx, s).join("agent-session-id"))
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| valid_session_id(id))
        .or_else(|| s.native_id.clone())
}
