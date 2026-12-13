//! Message turns: claims, the `msg_turns` ledger and the reads the turn engine needs, shared
//! with `src/messaging/store.ts`. The task store owns these tables (S5.6); every statement
//! matches the TypeScript one, so either side reads what the other wrote.
use super::{COLUMNS, message, writes::ensure_schema};
use crate::{StoreError, TaskStore};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;

type Result<T> = std::result::Result<T, StoreError>;

fn rows(db: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let out = stmt
        .query_map(params, message)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

/// `pendingFor`: the recipient's pending messages, oldest first.
pub fn pending_for(store: &mut TaskStore, to: &str) -> Result<Vec<Value>> {
    let db = ensure_schema(store)?;
    rows(
        db,
        &format!(
            "SELECT {COLUMNS} FROM messages WHERE recipient=? AND status='pending' ORDER BY id"
        ),
        [to],
    )
}

/// `claimPending`: every pending message of `to` becomes `delivered` under `turn_id`, in one
/// immediate transaction. Returns all messages the turn holds, so a launch that runs again
/// after a crash gets the same set (plus anything that arrived meanwhile), never a second copy.
pub fn claim_pending(
    store: &mut TaskStore,
    to: &str,
    turn_id: &str,
    now: f64,
) -> Result<Vec<Value>> {
    let db = ensure_schema(store)?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE messages SET status='delivered', delivered_at=?, turn_id=? WHERE recipient=? AND status='pending'",
        rusqlite::params![now, turn_id, to],
    )?;
    let out = rows(
        &tx,
        &format!("SELECT {COLUMNS} FROM messages WHERE turn_id=? AND recipient=? ORDER BY id"),
        [turn_id, to],
    )?;
    tx.commit()?;
    Ok(out)
}

/// `claimByIds`: claims exactly these messages while they are pending and returns only the
/// ones this call claimed, so nothing claimed earlier is sent again.
pub fn claim_by_ids(
    store: &mut TaskStore,
    to: &str,
    ids: &[String],
    turn_id: &str,
    now: f64,
) -> Result<Vec<Value>> {
    let db = ensure_schema(store)?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let mut out = Vec::new();
    for id in ids {
        let changed = tx.execute(
            "UPDATE messages SET status='delivered', delivered_at=?, turn_id=? WHERE id=? AND recipient=? AND status='pending'",
            rusqlite::params![now, turn_id, id, to],
        )?;
        if changed > 0
            && let Some(m) = tx
                .query_row(
                    &format!("SELECT {COLUMNS} FROM messages WHERE id=?"),
                    [id],
                    message,
                )
                .optional()?
        {
            out.push(m);
        }
    }
    tx.commit()?;
    Ok(out)
}

/// `claimedMessages`: what a turn delivered.
pub fn claimed(store: &mut TaskStore, turn_id: &str) -> Result<Vec<Value>> {
    let db = ensure_schema(store)?;
    rows(
        db,
        &format!("SELECT {COLUMNS} FROM messages WHERE turn_id=? ORDER BY id"),
        [turn_id],
    )
}

/// `releaseTurn`: the turn's delivered messages go back to pending.
pub fn release_turn(store: &mut TaskStore, turn_id: &str) -> Result<usize> {
    let db = ensure_schema(store)?;
    Ok(db.execute(
        "UPDATE messages SET status='pending', delivered_at=NULL, turn_id=NULL WHERE turn_id=? AND status='delivered'",
        [turn_id],
    )?)
}

/// `sentSince`: what `from` sent from `since` (seconds) on.
pub fn sent_since(store: &mut TaskStore, from: &str, since: f64) -> Result<Vec<Value>> {
    let db = ensure_schema(store)?;
    rows(
        db,
        &format!("SELECT {COLUMNS} FROM messages WHERE sender=? AND created_at>=? ORDER BY id"),
        rusqlite::params![from, since],
    )
}

/// `moveUndelivered`: a retry took the task's place. Its pending and held messages move to the
/// retry's thread; broker nudges speak of a run that is over, so they are marked read instead.
pub fn move_undelivered(
    store: &mut TaskStore,
    from: &str,
    to: &str,
    root_id: &str,
    now: f64,
) -> Result<Vec<Value>> {
    let db = ensure_schema(store)?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let (src, dst) = (format!("task:{from}"), format!("task:{to}"));
    tx.execute(
        "UPDATE messages SET status='read', read_at=? WHERE recipient=? AND kind='nudge' AND status='pending'",
        rusqlite::params![now, src],
    )?;
    let ids = {
        let mut stmt = tx.prepare(
            "SELECT id FROM messages WHERE recipient=? AND status IN ('pending','held') ORDER BY id",
        )?;
        stmt.query_map([&src], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut out = Vec::new();
    for id in &ids {
        tx.execute(
            "UPDATE messages SET recipient=?, task_id=?, root_id=? WHERE id=?",
            rusqlite::params![dst, to, root_id, id],
        )?;
        if let Some(m) = tx
            .query_row(
                &format!("SELECT {COLUMNS} FROM messages WHERE id=?"),
                [id],
                message,
            )
            .optional()?
        {
            out.push(m);
        }
    }
    tx.commit()?;
    Ok(out)
}

/// The tasks with pending messages, for the restart sweep (and the broker, S5.7).
pub fn pending_recipients(store: &mut TaskStore) -> Result<Vec<String>> {
    let db = ensure_schema(store)?;
    let mut stmt = db.prepare(
        "SELECT DISTINCT recipient FROM messages WHERE status='pending' AND recipient LIKE 'task:%' ORDER BY recipient",
    )?;
    let out = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

/// One `msg_turns` row.
pub struct TurnRow<'a> {
    pub id: &'a str,
    pub task_id: &'a str,
    pub root_id: &'a str,
    pub at: f64,
}

/// `recordTurn`: a turn id is used once; reusing one would undercount the cap and keep a stale
/// outcome, so a second record of the same id is a conflict.
pub fn record_turn(store: &mut TaskStore, t: &TurnRow<'_>) -> Result<()> {
    let db = ensure_schema(store)?;
    let inserted = db.execute(
        "INSERT OR IGNORE INTO msg_turns(id,task_id,root_id,started_at) VALUES(?,?,?,?)",
        rusqlite::params![t.id, t.task_id, t.root_id, t.at],
    )?;
    if inserted == 0 {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

/// Removes a turn that never started: unended, and no message was claimed under it. A queue
/// that failed after recording its turn leaves one behind.
pub fn discard_turn(store: &mut TaskStore, id: &str) -> Result<bool> {
    let db = ensure_schema(store)?;
    let removed = db.execute(
        "DELETE FROM msg_turns WHERE id=? AND ended_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM messages WHERE turn_id=?)",
        [id, id],
    )?;
    Ok(removed > 0)
}

/// Unended turns started before `before`: `(id, task_id)`.
pub fn open_turns(store: &mut TaskStore, before: f64) -> Result<Vec<(String, String)>> {
    let db = ensure_schema(store)?;
    let mut stmt =
        db.prepare("SELECT id, task_id FROM msg_turns WHERE ended_at IS NULL AND started_at<?")?;
    let rows = stmt
        .query_map([before], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// `turnsForTask`.
pub fn turns_for_task(store: &mut TaskStore, task_id: &str) -> Result<i64> {
    let db = ensure_schema(store)?;
    Ok(db.query_row(
        "SELECT COUNT(*) FROM msg_turns WHERE task_id=?",
        [task_id],
        |r| r.get(0),
    )?)
}

/// `endTurn`: the first end of a turn wins.
pub fn end_turn(store: &mut TaskStore, id: &str, outcome: &str, at: f64) -> Result<()> {
    let db = ensure_schema(store)?;
    db.execute(
        "UPDATE msg_turns SET ended_at=?, outcome=? WHERE id=? AND ended_at IS NULL",
        rusqlite::params![at, outcome, id],
    )?;
    Ok(())
}

/// The task's latest turn: `(ended_at, outcome)` (`lastTurnEndedAt`, `lastTurnOutcome`).
pub fn last_turn(
    store: &mut TaskStore,
    task_id: &str,
) -> Result<Option<(Option<f64>, Option<String>)>> {
    let db = ensure_schema(store)?;
    Ok(db
        .query_row(
            "SELECT ended_at, outcome FROM msg_turns WHERE task_id=? ORDER BY started_at DESC, rowid DESC LIMIT 1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// `lastTurnStartedAt`.
pub fn last_turn_started_at(store: &mut TaskStore, task_id: &str) -> Result<Option<f64>> {
    let db = ensure_schema(store)?;
    Ok(db.query_row(
        "SELECT MAX(started_at) FROM msg_turns WHERE task_id=?",
        [task_id],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::messages::{NewMessage, insert};

    fn store() -> (tempfile::TempDir, TaskStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TaskStore::open(dir.path()).unwrap();
        (dir, store)
    }

    fn send(store: &mut TaskStore, to: &str, body: &str, at: f64) -> String {
        let m = NewMessage {
            task_id: to.strip_prefix("task:"),
            root_id: to,
            from: "human",
            to,
            kind: "message",
            body,
            reply_to: None,
            request_id: None,
            held: false,
        };
        insert(store, &m, at).unwrap().0["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    const A: &str = "task:t-20261211-000000-aaaa";

    #[test]
    fn a_claim_is_idempotent_and_keeps_its_set() {
        let (_d, mut s) = store();
        let first = send(&mut s, A, "one", 1.0);
        let got = claim_pending(&mut s, A, "turn-1", 2.0).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["status"], "delivered");
        // A launch that runs again gets the same set, plus what arrived meanwhile.
        let second = send(&mut s, A, "two", 3.0);
        let again = claim_pending(&mut s, A, "turn-1", 4.0).unwrap();
        let ids: Vec<_> = again.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, [first.as_str(), second.as_str()]);
        assert!(pending_for(&mut s, A).unwrap().is_empty());
        // Released, they are pending again and no turn holds them.
        assert_eq!(release_turn(&mut s, "turn-1").unwrap(), 2);
        assert_eq!(pending_for(&mut s, A).unwrap().len(), 2);
        assert!(claimed(&mut s, "turn-1").unwrap().is_empty());
    }

    #[test]
    fn claim_by_ids_returns_only_what_it_claimed() {
        let (_d, mut s) = store();
        let one = send(&mut s, A, "one", 1.0);
        let got = claim_by_ids(&mut s, A, std::slice::from_ref(&one), "s1", 2.0).unwrap();
        assert_eq!(got.len(), 1);
        assert!(
            claim_by_ids(&mut s, A, &[one], "s2", 3.0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_turn_is_recorded_once_and_ends_once() {
        let (_d, mut s) = store();
        let row = TurnRow {
            id: "t#1.1",
            task_id: "t",
            root_id: A,
            at: 1.0,
        };
        record_turn(&mut s, &row).unwrap();
        assert!(matches!(
            record_turn(&mut s, &row),
            Err(StoreError::Conflict)
        ));
        assert_eq!(turns_for_task(&mut s, "t").unwrap(), 1);
        end_turn(&mut s, "t#1.1", "done", 5.0).unwrap();
        end_turn(&mut s, "t#1.1", "failed", 6.0).unwrap();
        assert_eq!(
            last_turn(&mut s, "t").unwrap(),
            Some((Some(5.0), Some("done".into())))
        );
        assert_eq!(last_turn_started_at(&mut s, "t").unwrap(), Some(1.0));
        assert_eq!(last_turn(&mut s, "other").unwrap(), None);
    }

    #[test]
    fn undelivered_messages_move_to_the_retry() {
        let (_d, mut s) = store();
        send(&mut s, A, "one", 1.0);
        let moved = move_undelivered(
            &mut s,
            "t-20261211-000000-aaaa",
            "t-20261211-000000-bbbb",
            "task:t-20261211-000000-bbbb",
            2.0,
        )
        .unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0]["to"], "task:t-20261211-000000-bbbb");
        assert_eq!(
            pending_recipients(&mut s).unwrap(),
            ["task:t-20261211-000000-bbbb"]
        );
    }

    #[test]
    fn a_turn_that_never_started_is_discarded_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TaskStore::open(dir.path()).unwrap();
        let row = TurnRow {
            id: "t-1#1.1",
            task_id: "t-1",
            root_id: "task:t-1",
            at: 1.0,
        };
        record_turn(&mut store, &row).unwrap();
        assert_eq!(open_turns(&mut store, 2.0).unwrap().len(), 1);
        assert!(open_turns(&mut store, 1.0).unwrap().is_empty());
        assert!(discard_turn(&mut store, "t-1#1.1").unwrap());
        assert!(!discard_turn(&mut store, "t-1#1.1").unwrap());
        assert_eq!(turns_for_task(&mut store, "t-1").unwrap(), 0);
    }
}
