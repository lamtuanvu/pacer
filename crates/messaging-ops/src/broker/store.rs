//! Persistent stall state, shared with the TypeScript `msg_liveness` table.
use pacer_store::{StoreError, TaskStore};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug)]
pub struct Row {
    pub node: String,
    pub reason: String,
    pub since: f64,
    pub attempts: i64,
    pub nudges: i64,
    pub next_at: f64,
    pub progress_mark: Option<String>,
    pub stalled_at: Option<f64>,
    pub escalated_at: Option<f64>,
    pub hook_set: Option<String>,
    pub hook_blocks: i64,
}
impl Row {
    pub fn value(&self) -> Value {
        json!({"node":self.node,"reason":self.reason,"since":self.since,"attempts":self.attempts,
            "nudges":self.nudges,"nextAt":self.next_at,"progressMark":self.progress_mark,
            "stalledAt":self.stalled_at,"escalatedAt":self.escalated_at})
    }
}
fn schema(store: &mut TaskStore) -> Result<&rusqlite::Connection> {
    let db = store.connection()?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS msg_liveness(
        node TEXT PRIMARY KEY, reason TEXT NOT NULL, since REAL NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
        nudges INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL, progress_mark TEXT NULL,
        stalled_at REAL NULL, escalated_at REAL NULL, hook_set TEXT NULL, hook_blocks INTEGER NOT NULL DEFAULT 0);")?;
    let names = db
        .prepare("PRAGMA table_info(msg_liveness)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !names.iter().any(|n| n == "nudges") {
        let result = db
            .execute_batch("ALTER TABLE msg_liveness ADD COLUMN nudges INTEGER NOT NULL DEFAULT 0");
        if let Err(error) = result {
            // A second connection may have added the column meanwhile.
            db.prepare("SELECT nudges FROM msg_liveness LIMIT 0")
                .map_err(|_| error)?;
        }
    }
    Ok(db)
}
fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        node: r.get(0)?,
        reason: r.get(1)?,
        since: r.get(2)?,
        attempts: r.get(3)?,
        nudges: r.get(4)?,
        next_at: r.get(5)?,
        progress_mark: r.get(6)?,
        stalled_at: r.get(7)?,
        escalated_at: r.get(8)?,
        hook_set: r.get(9)?,
        hook_blocks: r.get(10)?,
    })
}
const SELECT: &str = "SELECT node,reason,since,attempts,nudges,next_at,progress_mark,stalled_at,escalated_at,hook_set,hook_blocks FROM msg_liveness";
pub fn get(store: &mut TaskStore, node: &str) -> Result<Option<Row>> {
    Ok(schema(store)?
        .query_row(&format!("{SELECT} WHERE node=?"), [node], row)
        .optional()?)
}
pub fn list(store: &mut TaskStore) -> Result<Vec<Row>> {
    Ok(schema(store)?
        .prepare(&format!("{SELECT} ORDER BY node"))?
        .query_map([], row)?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn upsert(store: &mut TaskStore, r: &Row) -> Result<()> {
    schema(store)?.execute("INSERT INTO msg_liveness(node,reason,since,attempts,nudges,next_at,progress_mark,stalled_at,escalated_at) VALUES(?,?,?,?,?,?,?,?,?)
        ON CONFLICT(node) DO UPDATE SET reason=excluded.reason,since=excluded.since,attempts=excluded.attempts,nudges=excluded.nudges,next_at=excluded.next_at,
        progress_mark=excluded.progress_mark,stalled_at=excluded.stalled_at,escalated_at=excluded.escalated_at",
        params![r.node,r.reason,r.since,r.attempts,r.nudges,r.next_at,r.progress_mark,r.stalled_at,r.escalated_at])?;
    Ok(())
}
pub fn clear(store: &mut TaskStore, node: &str) -> Result<()> {
    schema(store)?.execute("DELETE FROM msg_liveness WHERE node=?", [node])?;
    Ok(())
}
/// Atomically count blocks on the same pending set. `upsert` never overwrites these fields.
pub fn hook_block(
    store: &mut TaskStore,
    node: &str,
    set: &str,
    now: f64,
    release_after: i64,
) -> Result<bool> {
    let db = schema(store)?;
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    tx.execute("INSERT INTO msg_liveness(node,reason,since,next_at,hook_set,hook_blocks) VALUES(?,'',?,?,?,1)
        ON CONFLICT(node) DO UPDATE SET hook_blocks=CASE WHEN hook_set IS excluded.hook_set THEN hook_blocks+1 ELSE 1 END,hook_set=excluded.hook_set",
        params![node,now,now,set])?;
    let n: i64 = tx.query_row(
        "SELECT hook_blocks FROM msg_liveness WHERE node=?",
        [node],
        |r| r.get(0),
    )?;
    if n > release_after {
        tx.execute("UPDATE msg_liveness SET reason=CASE WHEN reason='' THEN 'unread_external' ELSE reason END,
            stalled_at=COALESCE(stalled_at,?),escalated_at=COALESCE(escalated_at,?) WHERE node=?", params![now,now,node])?;
    }
    tx.commit()?;
    Ok(n <= release_after)
}
pub fn clear_hook_blocks(store: &mut TaskStore, node: &str) -> Result<()> {
    schema(store)?.execute(
        "UPDATE msg_liveness SET hook_set=NULL,hook_blocks=0 WHERE node=?",
        [node],
    )?;
    Ok(())
}
