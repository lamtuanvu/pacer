//! The assistant grant (`pag_`): one turn of one conversation, `assistant.tool` only (`issueAssistantGrant`,
//! `revokeAssistantGrants` in `src/dispatch/work.ts`).
//!
//! The grant shares the `work_grants` table with work grants; its distinct `kind` means a work-grant row can never
//! answer as an assistant grant or the reverse. Only the SHA-256 of the token is stored. Who may call with a live
//! grant is the caller-role table's to say (`pacer_server::caller_role`), which reads the same rows.
use crate::StoreError;
use rand::RngCore;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

/// The grant store's distinct kind (`ASSISTANT_GRANT_KIND`).
pub const KIND: &str = "assistant";

/// `CREATE TABLE IF NOT EXISTS work_grants` exactly as `src/dispatch/store.ts` creates it, with the two columns
/// it adds to an older database.
fn ensure(db: &Connection) -> Result<(), StoreError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL DEFAULT 'work', conversation_id TEXT NOT NULL DEFAULT '');",
    )?;
    let columns = db
        .prepare("SELECT name FROM pragma_table_info('work_grants')")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|c| c == "kind") {
        db.execute_batch("ALTER TABLE work_grants ADD COLUMN kind TEXT NOT NULL DEFAULT 'work'")?;
    }
    if !columns.iter().any(|c| c == "conversation_id") {
        db.execute_batch(
            "ALTER TABLE work_grants ADD COLUMN conversation_id TEXT NOT NULL DEFAULT ''",
        )?;
    }
    Ok(())
}

/// `tokenHash`: lowercase hex SHA-256 of the token.
pub fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Issue the per-turn grant, valid until `expires_at` (seconds). The token is returned once and never stored.
pub fn issue(
    db: &Connection,
    turn_id: &str,
    conversation_id: &str,
    expires_at: f64,
    now: f64,
) -> Result<String, StoreError> {
    if turn_id.is_empty() || conversation_id.is_empty() {
        return Err(StoreError::Admission(
            "An assistant grant binds one turn of one conversation".into(),
        ));
    }
    if expires_at.is_nan() || expires_at <= now {
        return Err(StoreError::Admission(
            "An assistant grant must expire after now".into(),
        ));
    }
    ensure(db)?;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let token = format!(
        "pag_{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind,conversation_id) VALUES(?1,?2,0,?3,0,?4,?5)",
        params![token_hash(&token), turn_id, expires_at, KIND, conversation_id],
    )?;
    Ok(token)
}

/// What a live `pag_` token is bound to (`AssistantGrant`).
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub turn_id: String,
    pub conversation_id: String,
    pub expires_at: f64,
}

/// `^pag_[0-9a-f]{64}$`.
pub fn well_formed(token: &str) -> bool {
    token.len() == 68
        && token.starts_with("pag_")
        && token[4..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `authorizeAssistantGrant`: the grant a token names while it is live. A malformed, unknown, expired or revoked
/// token, or a row of another kind, is `None`: it never answers as anyone else's identity.
pub fn authorize(db: &Connection, token: &str, now: f64) -> Result<Option<Grant>, StoreError> {
    if !well_formed(token) {
        return Ok(None);
    }
    ensure(db)?;
    let row = db.query_row(
        "SELECT kind, task_id, conversation_id, expires, revoked FROM work_grants WHERE hash=?1",
        [token_hash(token)],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        },
    );
    let (kind, turn_id, conversation_id, expires_at, revoked) = match row {
        Ok(row) => row,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(
        (kind == KIND && revoked == 0 && expires_at > now).then_some(Grant {
            turn_id,
            conversation_id,
            expires_at,
        }),
    )
}

/// End of turn, cancellation or the deadline: every grant of the turn stops answering at once.
pub fn revoke(db: &Connection, turn_id: &str) -> Result<usize, StoreError> {
    ensure(db)?;
    Ok(db.execute(
        "UPDATE work_grants SET revoked=1 WHERE task_id=?1 AND kind=?2",
        params![turn_id, KIND],
    )?)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn row(db: &Connection, token: &str) -> (String, String, String, f64, i64) {
        db.query_row(
            "SELECT kind, task_id, conversation_id, expires, revoked FROM work_grants WHERE hash=?1",
            [token_hash(token)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap()
    }

    #[test]
    fn a_grant_is_hashed_bound_to_one_turn_and_revoked_with_it() {
        let db = Connection::open_in_memory().unwrap();
        let token = issue(&db, "turn-1", "conv-1", 200.0, 100.0).unwrap();
        assert!(token.starts_with("pag_") && token.len() == 68);
        assert!(token[4..].bytes().all(|b| b.is_ascii_hexdigit()));
        // The token itself is nowhere in the table.
        let stored: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM work_grants WHERE hash=?1 OR task_id=?1",
                [&token],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, 0);
        assert_eq!(
            row(&db, &token),
            (
                "assistant".into(),
                "turn-1".into(),
                "conv-1".into(),
                200.0,
                0
            )
        );
        let other = issue(&db, "turn-2", "conv-1", 200.0, 100.0).unwrap();
        assert_ne!(token, other);
        assert_eq!(revoke(&db, "turn-1").unwrap(), 1);
        assert_eq!(row(&db, &token).4, 1);
        assert_eq!(row(&db, &other).4, 0);
    }

    #[test]
    fn only_a_live_well_formed_assistant_row_authorizes() {
        let db = Connection::open_in_memory().unwrap();
        let token = issue(&db, "turn-1", "conv-1", 200.0, 100.0).unwrap();
        let grant = authorize(&db, &token, 150.0).unwrap().unwrap();
        assert_eq!(
            (grant.turn_id.as_str(), grant.conversation_id.as_str()),
            ("turn-1", "conv-1")
        );
        // Expired at its deadline, never after.
        assert!(authorize(&db, &token, 200.0).unwrap().is_none());
        // Malformed, unknown, upper-case and work-kind tokens are refused.
        assert!(authorize(&db, "pag_short", 150.0).unwrap().is_none());
        assert!(
            authorize(&db, &format!("pag_{}", "0".repeat(64)), 150.0)
                .unwrap()
                .is_none()
        );
        assert!(
            authorize(&db, &token.to_uppercase(), 150.0)
                .unwrap()
                .is_none()
        );
        let work = format!("pag_{}", "1".repeat(64));
        db.execute(
            "INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind,conversation_id) VALUES(?1,'turn-1',1,9e9,0,'work','')",
            [token_hash(&work)],
        )
        .unwrap();
        assert!(authorize(&db, &work, 150.0).unwrap().is_none());
        revoke(&db, "turn-1").unwrap();
        assert!(authorize(&db, &token, 150.0).unwrap().is_none());
    }

    #[test]
    fn a_work_grant_of_the_same_task_id_is_not_revoked_as_an_assistant_grant() {
        let db = Connection::open_in_memory().unwrap();
        ensure(&db).unwrap();
        db.execute_batch(
            "INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind,conversation_id) VALUES('h','turn-1',1,9e9,0,'work','')",
        )
        .unwrap();
        issue(&db, "turn-1", "conv", 200.0, 100.0).unwrap();
        revoke(&db, "turn-1").unwrap();
        let live: i64 = db
            .query_row("SELECT revoked FROM work_grants WHERE hash='h'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(live, 0);
    }

    #[test]
    fn a_grant_needs_a_turn_a_conversation_and_a_future_deadline() {
        let db = Connection::open_in_memory().unwrap();
        assert!(issue(&db, "", "c", 200.0, 100.0).is_err());
        assert!(issue(&db, "t", "", 200.0, 100.0).is_err());
        assert!(issue(&db, "t", "c", 100.0, 100.0).is_err());
        assert!(issue(&db, "t", "c", f64::NAN, 100.0).is_err());
    }

    #[test]
    fn an_older_table_gains_the_kind_and_conversation_columns() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0)",
        )
        .unwrap();
        let token = issue(&db, "t", "c", 200.0, 100.0).unwrap();
        assert_eq!(row(&db, &token).0, "assistant");
    }
}
