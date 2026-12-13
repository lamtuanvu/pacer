//! Conversation idempotency and attachment ownership share the task transaction.
use crate::{StoreError, TaskStore, attachments};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

pub fn request(store: &mut TaskStore, id: &str) -> Result<Option<(String, String)>, StoreError> {
    let db = store.connection()?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS session_requests (id TEXT PRIMARY KEY, payload TEXT NOT NULL, task TEXT NOT NULL)")?;
    Ok(db
        .query_row(
            "SELECT payload,task FROM session_requests WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub fn create(
    store: &mut TaskStore,
    task: &Value,
    payload: &str,
    ids: &[String],
    now: f64,
) -> Result<(), StoreError> {
    request(
        store,
        task["requestId"]
            .as_str()
            .ok_or(StoreError::InvalidRecord)?,
    )?;
    attachments::ensure_schema(store).map_err(|e| StoreError::Admission(e.message))?;
    let draft = task["sessionDraftId"]
        .as_str()
        .ok_or(StoreError::InvalidRecord)?;
    for id in ids {
        attachments::read(store, draft, id, now).map_err(|e| StoreError::Admission(e.message))?;
    }
    store.create_with(task, now, |db| {
        attachments::claim_in(db, draft, task["id"].as_str().unwrap_or_default(), ids, now)
            .map_err(|e| StoreError::Admission(e.message))?;
        db.execute(
            "INSERT INTO session_requests(id,payload,task) VALUES(?,?,?)",
            params![task["requestId"].as_str(), payload, task["id"].as_str()],
        )?;
        Ok(())
    })
}
