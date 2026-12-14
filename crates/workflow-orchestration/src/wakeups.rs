//! Durable root-run wake-ups. Ordering and the normal 30-second coalescing window
//! mirror `workflow/wakeups.ts` and `workflow/budget.ts`.
use crate::ports::Store;

use pacer_foundation::api::CoreError;
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};

#[derive(Debug, Clone, PartialEq)]
pub struct Wakeup {
    pub run_id: String,
    pub cause: String,
    pub reference: String,
    pub created_at: f64,
    pub turn_id: Option<String>,
    pub done_at: Option<f64>,
    pub by_person: bool,
}

pub fn enqueue<S: Store>(
    db: &Connection,
    run: &str,
    cause: &str,
    reference: &str,
    by_person: bool,
    now: f64,
) -> Result<(), CoreError> {
    let root = S::root_run_id(db, run)?;
    let inserted = db.execute("INSERT OR IGNORE INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES (?,?,?,?,?)", params![root,cause,reference,now,by_person]).map_err(internal)?;
    if inserted == 0 {
        db.execute("UPDATE workflow_wakeups SET done_at=NULL,turn_id=NULL,created_at=?,by_person=CASE WHEN ? THEN 1 ELSE by_person END WHERE run_id=? AND cause=? AND ref=? AND done_at IS NOT NULL",params![now,by_person,root,cause,reference]).map_err(internal)?;
    }
    Ok(())
}

pub fn open(db: &Connection, run: &str) -> Result<Vec<Wakeup>, CoreError> {
    read(db, "run_id = ? AND turn_id IS NULL", run)
}

pub fn claimed(db: &Connection, turn: &str) -> Result<Vec<Wakeup>, CoreError> {
    read(db, "turn_id = ?", turn)
}

fn read(db: &Connection, predicate: &str, id: &str) -> Result<Vec<Wakeup>, CoreError> {
    let mut stmt = db.prepare(&format!("SELECT run_id,cause,ref,created_at,turn_id,done_at,by_person FROM workflow_wakeups WHERE done_at IS NULL AND {predicate} ORDER BY created_at,cause,ref")).map_err(internal)?;
    stmt.query_map([id], |r| {
        Ok(Wakeup {
            run_id: r.get(0)?,
            cause: r.get(1)?,
            reference: r.get(2)?,
            created_at: r.get(3)?,
            turn_id: r.get(4)?,
            done_at: r.get(5)?,
            by_person: r.get(6)?,
        })
    })
    .map_err(internal)?
    .collect::<Result<_, _>>()
    .map_err(internal)
}

/// Caller holds the immediate turn-creation transaction.
pub fn claim(db: &Connection, run: &str, turn: &str) -> Result<Vec<Wakeup>, CoreError> {
    db.execute("UPDATE workflow_wakeups SET turn_id=? WHERE run_id=? AND turn_id IS NULL AND done_at IS NULL",params![turn,run]).map_err(internal)?;
    claimed(db, turn)
}

pub fn release(db: &Connection, turn: &str) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_wakeups SET turn_id=NULL WHERE turn_id=? AND done_at IS NULL",
        [turn],
    )
    .map_err(internal)?;
    Ok(())
}

pub fn complete(db: &Connection, turn: &str, now: f64) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_wakeups SET done_at=? WHERE turn_id=? AND done_at IS NULL",
        params![now, turn],
    )
    .map_err(internal)?;
    Ok(())
}

pub fn coalesced(now: f64, wakes: &[Wakeup]) -> bool {
    wakes.iter().any(|w| w.by_person)
        || wakes
            .iter()
            .map(|w| w.created_at)
            .reduce(f64::min)
            .is_some_and(|oldest| now - oldest >= 30.0)
}
