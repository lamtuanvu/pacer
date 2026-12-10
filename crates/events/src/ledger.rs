//! The pump's durable ledgers and change-log cursor (`src/link/ledger.ts`). They live in
//! `tasks.db` beside the tasks table, with the DDL the TypeScript store creates, so a tick reads
//! and writes only the rows for the tasks it touches. The legacy `link/task-*.json` ledgers are
//! not read or written (DROP10).
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;

pub type Result<T> = rusqlite::Result<T>;

const DDL: &str = "CREATE TABLE IF NOT EXISTS pump_seen(task_id TEXT PRIMARY KEY, data TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS pump_state(task_id TEXT PRIMARY KEY, state TEXT NOT NULL, event_at REAL);
 CREATE TABLE IF NOT EXISTS pump_cursor(id INTEGER PRIMARY KEY CHECK(id=1), seq INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS pump_session(task_id TEXT PRIMARY KEY);
 CREATE TABLE IF NOT EXISTS pump_reconcile(id INTEGER PRIMARY KEY CHECK(id=1), at REAL NOT NULL);";

pub fn ensure(db: &Connection) -> Result<()> {
    db.execute_batch(DDL)
}

/// One task's published-diff state: the last published data, its visible state and when an
/// event was last emitted. As a JSON row it is `{id, state?, data?, eventAt?}`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: String,
    pub state: Option<String>,
    pub data: Option<Value>,
    pub event_at: Option<f64>,
}

impl Row {
    pub fn to_value(&self) -> Value {
        let mut row = json!({"id": self.id});
        if let Some(data) = &self.data {
            row["data"] = data.clone();
        }
        if let Some(state) = &self.state {
            row["state"] = json!(state);
        }
        if let Some(at) = self.event_at {
            row["eventAt"] = json!(at);
        }
        row
    }
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.to_owned(),
            state: value
                .get("state")
                .and_then(Value::as_str)
                .map(str::to_owned),
            data: value.get("data").filter(|d| !d.is_null()).cloned(),
            event_at: value.get("eventAt").and_then(Value::as_f64),
        })
    }
}

fn chunks(ids: &[String]) -> impl Iterator<Item = &[String]> {
    ids.chunks(400)
}

pub fn read(db: &Connection, ids: &[String]) -> Result<HashMap<String, Row>> {
    let mut out: HashMap<String, Row> = HashMap::new();
    for part in chunks(ids) {
        let marks = vec!["?"; part.len()].join(",");
        let mut seen = db.prepare(&format!(
            "SELECT task_id, data FROM pump_seen WHERE task_id IN ({marks})"
        ))?;
        for row in seen.query_map(rusqlite::params_from_iter(part.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, data) = row?;
            let entry = out.entry(id.clone()).or_default();
            entry.id = id;
            entry.data = serde_json::from_str(&data).ok();
        }
        let mut states = db.prepare(&format!(
            "SELECT task_id, state, event_at FROM pump_state WHERE task_id IN ({marks})"
        ))?;
        for row in states.query_map(rusqlite::params_from_iter(part.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<f64>>(2)?,
            ))
        })? {
            let (id, state, at) = row?;
            let entry = out.entry(id.clone()).or_default();
            entry.id = id;
            entry.state = Some(state);
            entry.event_at = at;
        }
    }
    Ok(out)
}

/// Writes rows without its own transaction: the pump wraps the whole checkpoint.
pub fn write(db: &Connection, rows: &[Row]) -> Result<()> {
    for row in rows {
        if let Some(data) = &row.data {
            db.execute(
                "INSERT OR REPLACE INTO pump_seen(task_id,data) VALUES(?,?)",
                params![row.id, data.to_string()],
            )?;
        }
        if let Some(state) = &row.state {
            db.execute(
                "INSERT INTO pump_state(task_id,state,event_at) VALUES(?,?,COALESCE(?,(SELECT event_at FROM pump_state WHERE task_id=?))) ON CONFLICT(task_id) DO UPDATE SET state=excluded.state,event_at=excluded.event_at",
                params![row.id, state, row.event_at, row.id],
            )?;
        } else if let Some(at) = row.event_at {
            db.execute(
                "UPDATE pump_state SET event_at=? WHERE task_id=?",
                params![at, row.id],
            )?;
        }
    }
    Ok(())
}

pub fn read_cursor(db: &Connection) -> Result<Option<i64>> {
    db.query_row("SELECT seq FROM pump_cursor WHERE id=1", [], |r| r.get(0))
        .optional()
}
pub fn write_cursor(db: &Connection, seq: i64) -> Result<()> {
    db.execute(
        "INSERT INTO pump_cursor(id,seq) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET seq=excluded.seq",
        [seq],
    )
    .map(|_| ())
}
pub fn read_reconcile_at(db: &Connection) -> Result<Option<f64>> {
    db.query_row("SELECT at FROM pump_reconcile WHERE id=1", [], |r| r.get(0))
        .optional()
}
pub fn write_reconcile_at(db: &Connection, at: f64) -> Result<()> {
    db.execute(
        "INSERT INTO pump_reconcile(id,at) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET at=excluded.at",
        [at],
    )
    .map(|_| ())
}
pub fn is_empty(db: &Connection) -> Result<bool> {
    db.query_row(
        "SELECT CASE WHEN EXISTS(SELECT 1 FROM pump_seen) OR EXISTS(SELECT 1 FROM pump_state) THEN 0 ELSE 1 END",
        [],
        |r| r.get::<_, i64>(0),
    )
    .map(|quiet| quiet != 0)
}

fn ids(db: &Connection, sql: &str) -> Result<Vec<String>> {
    db.prepare(sql)?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_>>()
}
/// Queued and running tasks: bounded by open work.
pub fn non_terminal_ids(db: &Connection) -> Result<Vec<String>> {
    ids(
        db,
        "SELECT id FROM tasks WHERE state IN ('queued','running') AND archived=0",
    )
}
/// Tasks whose backend still records a live worker.
pub fn live_ids(db: &Connection) -> Result<Vec<String>> {
    ids(
        db,
        "SELECT id FROM tasks WHERE json_extract(record, '$.live') IS NOT NULL",
    )
}
/// Tasks the pump saw with a live session. Rows whose task is gone or archived are deleted.
pub fn registry_ids(db: &Connection) -> Result<Vec<String>> {
    let _ = db.execute(
        "DELETE FROM pump_session WHERE task_id IN (SELECT ps.task_id FROM pump_session ps LEFT JOIN tasks t ON t.id=ps.task_id WHERE t.id IS NULL OR t.archived=1)",
        [],
    );
    ids(db, "SELECT task_id FROM pump_session")
}
pub fn write_sessions(db: &Connection, keep: &[String], drop: &[String]) -> Result<()> {
    for id in keep.iter().filter(|id| pacer_store::is_task_id(id)) {
        db.execute(
            "INSERT OR IGNORE INTO pump_session(task_id) VALUES(?)",
            [id],
        )?;
    }
    for id in drop.iter().filter(|id| pacer_store::is_task_id(id)) {
        db.execute("DELETE FROM pump_session WHERE task_id=?", [id])?;
    }
    Ok(())
}

pub fn changes_head(db: &Connection) -> Result<i64> {
    db.query_row("SELECT MAX(seq) FROM task_changes", [], |r| {
        r.get::<_, Option<i64>>(0)
    })
    .map(|head| head.unwrap_or(0))
}

pub struct Changes {
    pub task_ids: Vec<String>,
    pub last_seq: Option<i64>,
    pub head: i64,
    pub gap: bool,
}

/// `taskChangesSince`: `gap` when the cursor is older than the retained window or ahead of the
/// log, so the caller reconciles instead of trusting an empty list.
pub fn changes_since(db: &Connection, cursor: i64, limit: i64) -> Result<Changes> {
    let head = changes_head(db)?;
    let empty = |gap| Changes {
        task_ids: vec![],
        last_seq: None,
        head,
        gap,
    };
    if cursor > head {
        return Ok(empty(true));
    }
    if head == 0 {
        return Ok(empty(false));
    }
    let oldest: i64 = db.query_row("SELECT MIN(seq) FROM task_changes", [], |r| r.get(0))?;
    if cursor < oldest - 1 {
        return Ok(empty(true));
    }
    let mut stmt =
        db.prepare("SELECT seq, task_id FROM task_changes WHERE seq > ? ORDER BY seq ASC LIMIT ?")?;
    let rows = stmt
        .query_map(params![cursor, limit], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>>>()?;
    Ok(Changes {
        last_seq: rows.last().map(|r| r.0),
        task_ids: rows.into_iter().map(|r| r.1).collect(),
        head,
        gap: false,
    })
}

/// Newest-first page of unarchived task ids.
pub fn id_page(db: &Connection, before: Option<&str>, limit: i64) -> Result<Vec<String>> {
    match before {
        None => db
            .prepare("SELECT id FROM tasks WHERE archived=0 ORDER BY id DESC LIMIT ?")?
            .query_map([limit], |r| r.get(0))?
            .collect(),
        Some(before) => db
            .prepare("SELECT id FROM tasks WHERE archived=0 AND id<? ORDER BY id DESC LIMIT ?")?
            .query_map(params![before, limit], |r| r.get(0))?
            .collect(),
    }
}

/// Records for ids, the pump's `deps.tasks`: engine-owned kinds stay out of link events.
pub fn records(db: &Connection, ids: &[String]) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for part in chunks(ids) {
        let marks = vec!["?"; part.len()].join(",");
        let mut stmt = db.prepare(&format!(
            "SELECT record FROM tasks WHERE id IN ({marks}) ORDER BY id DESC"
        ))?;
        for record in stmt.query_map(rusqlite::params_from_iter(part.iter()), |r| {
            r.get::<_, String>(0)
        })? {
            if let Ok(task) = serde_json::from_str::<Value>(&record?) {
                let kind = task["kind"].as_str().unwrap_or("");
                if kind != "orchestrate" && kind != "workflow-root" {
                    out.push(task);
                }
            }
        }
    }
    Ok(out)
}

const UPDATED_AT: &str = "MAX(created_at,
    COALESCE(json_extract(record,'$.attempts[#-1].startedAt'),0),
    COALESCE(json_extract(record,'$.attempts[#-1].endedAt'),0),
    COALESCE(json_extract(record,'$.attemptStartedAt'),0),
    COALESCE(json_extract(record,'$.reviewRequest.at'),0),
    COALESCE(json_extract(record,'$.stopPending.requestedAt'),0),
    COALESCE(json_extract(record,'$.question.at'),0),
    COALESCE(json_extract(record,'$.question.answeredAt'),0))";

/// The bounded recent window (`snapshotTaskIds`): unarchived, not dismissed, updated within a day.
pub fn snapshot_ids(db: &Connection, now: f64) -> Result<Vec<String>> {
    db.prepare(&format!(
        "SELECT id FROM tasks WHERE archived=0 AND COALESCE(json_extract(record,'$.dismissed'),0)=0 AND {UPDATED_AT}>=? ORDER BY {UPDATED_AT} DESC, id DESC LIMIT 200"
    ))?
    .query_map([now - 86400.0], |r| r.get(0))?
    .collect()
}

/// Runs `f` in an immediate transaction and commits, or rolls back on error.
pub fn transaction<T>(db: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    db.execute_batch("BEGIN IMMEDIATE")?;
    match f() {
        Ok(value) => {
            db.execute_batch("COMMIT")?;
            Ok(value)
        }
        Err(error) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}
