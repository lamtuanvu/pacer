//! Work grants (`pwg_`), enforcement identities (`pet_`), the delegated-subtree scope and the
//! work event and wait bookkeeping they share (`src/dispatch/work.ts`,
//! `src/dispatch/enforcement-token.ts`).
//!
//! Everything here runs on one `tasks.db` connection, so a caller can place a check and its
//! effect in one transaction. Tokens are stored as SHA-256 hashes; the plain token exists only in
//! the env of the attempt that was given it.
#![allow(clippy::result_large_err)]
use crate::state::{get_work, read_task};
use pacer_foundation::api::{Code, CoreError};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

fn refuse(message: &str) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// The stored form of a token.
pub fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// `<prefix>` plus 64 hex digits from the OS generator.
fn token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    let mut out = String::from(prefix);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn well_formed(token: &str, prefix: &str) -> bool {
    token.strip_prefix(prefix).is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn attempts(task: &Value) -> i64 {
    task["attempts"].as_array().map_or(0, Vec::len) as i64
}

fn timeout(task: &Value) -> f64 {
    task["timeoutS"].as_f64().unwrap_or(1800.0)
}

/// `issueWorkGrant`: a scoped grant for the running attempt of a task that may delegate.
pub fn issue_work_grant(
    db: &Connection,
    id: &str,
    attempt: i64,
    now: f64,
) -> Result<String, CoreError> {
    let work = get_work(db, id).map_err(|e| internal(e.0))?;
    let task = read_task(db, id).map_err(|e| internal(e.0))?;
    let (Some(work), Some(task)) = (work, task) else {
        return Err(refuse("Task cannot receive a delegation grant"));
    };
    if work["options"]["allowDelegation"] != true || task["state"] != "running" {
        return Err(refuse("Task cannot receive a delegation grant"));
    }
    let token = token("pwg_");
    let expires = (now + timeout(&task)).min(
        work["options"]["expiresAt"]
            .as_f64()
            .unwrap_or(f64::INFINITY),
    );
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,kind) VALUES(?,?,?,?,'work')",
        params![token_hash(&token), id, attempt, expires],
    )
    .map_err(internal)?;
    Ok(token)
}

/// `authorizeWorkGrant`: the work node the live grant belongs to.
pub fn authorize_work_grant(db: &Connection, token: &str, now: f64) -> Result<Value, CoreError> {
    if !well_formed(token, "pwg_") {
        return Err(refuse("Invalid work grant"));
    }
    let row: Option<(String, i64, f64, i64, String)> = db
        .query_row(
            "SELECT task_id,attempt,expires,revoked,kind FROM work_grants WHERE hash=?",
            [token_hash(token)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(internal)?;
    let expired = || refuse("Expired or revoked work grant");
    let Some((task_id, attempt, expires, revoked, kind)) = row else {
        return Err(expired());
    };
    let task = read_task(db, &task_id).map_err(|e| internal(e.0))?;
    let live = task
        .as_ref()
        .is_some_and(|t| t["state"] == "running" && attempts(t) + 1 == attempt);
    if kind != "work" || revoked != 0 || expires <= now || !live {
        return Err(expired());
    }
    get_work(db, &task_id)
        .map_err(|e| internal(e.0))?
        .ok_or_else(expired)
}

/// `revokeWorkGrants`.
pub fn revoke_work_grants(db: &Connection, id: &str) -> Result<(), CoreError> {
    db.execute("UPDATE work_grants SET revoked=1 WHERE task_id=?", [id])
        .map(drop)
        .map_err(internal)
}

/// `requireWorkScope`: the caller's node when `id` is inside its subtree. With `review`, the
/// caller's own task is refused (a reviewer is strictly above what it reviews).
pub fn require_work_scope(
    db: &Connection,
    token: &str,
    id: &str,
    review: bool,
    now: f64,
) -> Result<Value, CoreError> {
    let caller = authorize_work_grant(db, token, now)?;
    let own = caller["taskId"].as_str().unwrap_or_default().to_owned();
    let mut cursor = get_work(db, id).map_err(|e| internal(e.0))?;
    let mut seen = HashSet::new();
    while let Some(node) = cursor {
        let node_id = node["taskId"].as_str().unwrap_or_default().to_owned();
        if node_id == own {
            if review && id == own {
                break;
            }
            return Ok(caller);
        }
        if !seen.insert(node_id) {
            break;
        }
        cursor = match node["parentId"].as_str() {
            Some(parent) => get_work(db, parent).map_err(|e| internal(e.0))?,
            None => None,
        };
    }
    Err(refuse("Operation is outside the delegated subtree"))
}

/// `issueEnforcementToken`: the identity a strict attempt reports a native child denial with.
pub fn issue_enforcement_token(
    db: &Connection,
    id: &str,
    attempt: i64,
    now: f64,
) -> Result<String, CoreError> {
    let refused = || refuse("Task cannot receive a strict enforcement identity");
    let work = get_work(db, id).map_err(|e| internal(e.0))?;
    let task = read_task(db, id).map_err(|e| internal(e.0))?;
    let (Some(work), Some(task)) = (work, task) else {
        return Err(refused());
    };
    if work["options"]["delegationEnforcement"] != "strict"
        || task["state"] != "running"
        || attempt != attempts(&task) + 1
    {
        return Err(refused());
    }
    let token = token("pet_");
    let expires = (now + timeout(&task)).min(
        work["options"]["expiresAt"]
            .as_f64()
            .unwrap_or(f64::INFINITY),
    );
    let tx = db.unchecked_transaction().map_err(internal)?;
    tx.execute(
        "UPDATE enforcement_tokens SET revoked=1 WHERE task_id=? AND attempt=?",
        params![id, attempt],
    )
    .map_err(internal)?;
    tx.execute(
        "INSERT INTO enforcement_tokens(hash,task_id,attempt,expires) VALUES(?,?,?,?)",
        params![token_hash(&token), id, attempt, expires],
    )
    .map_err(internal)?;
    tx.commit().map_err(internal)?;
    Ok(token)
}

/// `authorizeEnforcementToken`: the task and attempt a live `pet_` identity names.
pub fn authorize_enforcement_token(
    db: &Connection,
    token: &str,
    now: f64,
) -> Result<(String, i64), CoreError> {
    if !well_formed(token, "pet_") {
        return Err(refuse("Invalid enforcement identity"));
    }
    let expired = || refuse("Expired or revoked enforcement identity");
    let row: Option<(String, i64, f64, i64)> = db
        .query_row(
            "SELECT task_id,attempt,expires,revoked FROM enforcement_tokens WHERE hash=?",
            [token_hash(token)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((task_id, attempt, expires, revoked)) = row else {
        return Err(expired());
    };
    let task = read_task(db, &task_id).map_err(|e| internal(e.0))?;
    let work = get_work(db, &task_id).map_err(|e| internal(e.0))?;
    let live = task
        .as_ref()
        .is_some_and(|t| t["state"] == "running" && attempts(t) + 1 == attempt);
    let strict = work
        .as_ref()
        .is_some_and(|w| w["options"]["delegationEnforcement"] == "strict");
    if revoked != 0 || expires <= now || !live || !strict {
        return Err(expired());
    }
    Ok((task_id, attempt))
}

/// `revokeEnforcementTokens`.
pub fn revoke_enforcement_tokens(db: &Connection, id: &str) -> Result<(), CoreError> {
    db.execute(
        "UPDATE enforcement_tokens SET revoked=1 WHERE task_id=?",
        [id],
    )
    .map(drop)
    .map_err(internal)
}

/// `appendWorkEvent`: one row on the node's root. A task with no work node records nothing.
pub fn append_work_event(
    db: &Connection,
    id: &str,
    now: f64,
    kind: &str,
    data: &Value,
) -> Result<(), CoreError> {
    let text = serde_json::to_string(data).map_err(internal)?;
    if text.len() > 256 * 1024 {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Work record exceeds 256 KiB",
        ));
    }
    db.execute(
        "INSERT INTO work_events(root_id,task_id,at,kind,data) SELECT root_id,task_id,?,?,? FROM work_nodes WHERE task_id=?",
        params![now, kind, text, id],
    )
    .map(drop)
    .map_err(internal)
}

/// The kinds of wait a node accumulates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Queue,
    Dependency,
    Child,
    Capacity,
}

impl Wait {
    fn kind(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Dependency => "dependency",
            Self::Child => "child",
            Self::Capacity => "capacity",
        }
    }
}

/// `setWorkWait`: open or close one wait without double counting.
pub fn set_work_wait(
    db: &Connection,
    id: &str,
    wait: Wait,
    waiting: bool,
    now: f64,
) -> Result<(), CoreError> {
    let kind = wait.kind();
    let row: Option<Option<f64>> = db
        .query_row(
            "SELECT started_at FROM work_waits WHERE task_id=? AND kind=?",
            params![id, kind],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let written = match row {
        None => db.execute(
            "INSERT INTO work_waits(task_id,kind,started_at,total_seconds,refs) VALUES(?,?,?,0,?)",
            params![id, kind, waiting.then_some(now), i64::from(waiting)],
        ),
        Some(None) if waiting => db.execute(
            "UPDATE work_waits SET started_at=?,refs=1 WHERE task_id=? AND kind=?",
            params![now, id, kind],
        ),
        Some(Some(started)) if !waiting => db.execute(
            "UPDATE work_waits SET total_seconds=total_seconds+?,started_at=NULL,refs=0 WHERE task_id=? AND kind=?",
            params![(now - started).max(0.0), id, kind],
        ),
        Some(_) => Ok(0),
    };
    written.map(drop).map_err(internal)
}

/// `beginChildWait`: the parent waits for a child; nested waits share one interval.
pub fn begin_child_wait(db: &Connection, id: &str, now: f64) -> Result<(), CoreError> {
    let row: Option<Option<f64>> = db
        .query_row(
            "SELECT started_at FROM work_waits WHERE task_id=? AND kind='child'",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    match row {
        Some(Some(_)) => db
            .execute(
                "UPDATE work_waits SET refs=refs+1 WHERE task_id=? AND kind='child'",
                [id],
            )
            .map(drop)
            .map_err(internal),
        _ => set_work_wait(db, id, Wait::Child, true, now),
    }
}

/// `endChildWait`.
pub fn end_child_wait(db: &Connection, id: &str, now: f64) -> Result<(), CoreError> {
    let refs: Option<i64> = db
        .query_row(
            "SELECT refs FROM work_waits WHERE task_id=? AND kind='child'",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    match refs {
        None => Ok(()),
        Some(refs) if refs <= 0 => Ok(()),
        Some(refs) if refs > 1 => db
            .execute(
                "UPDATE work_waits SET refs=refs-1 WHERE task_id=? AND kind='child'",
                [id],
            )
            .map(drop)
            .map_err(internal),
        Some(_) => set_work_wait(db, id, Wait::Child, false, now),
    }
}

/// `pendingDependencies`: the dependencies neither accepted nor waived.
pub fn pending_work_dependencies(db: &Connection, id: &str) -> Result<Vec<String>, CoreError> {
    crate::state::dependencies(db, id).map_err(|e| internal(e.0))
}

/// `pendingChildren`: the children neither accepted nor waived.
pub fn pending_children(db: &Connection, id: &str) -> Result<Vec<Value>, CoreError> {
    let mut statement = db
        .prepare("SELECT task_id FROM work_nodes WHERE parent_id=?")
        .map_err(internal)?;
    let ids = statement
        .query_map([id], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    let mut pending = Vec::new();
    for child in ids {
        let Some(task) = read_task(db, &child).map_err(|e| internal(e.0))? else {
            continue;
        };
        let waived: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM work_dependency_waivers WHERE task_id=? AND dependency_id=?)",
                params![id, child],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if task.pointer("/review/accepted") != Some(&Value::Bool(true)) && !waived {
            pending.push(task);
        }
    }
    Ok(pending)
}

/// `syncDependencyWait`: the dependency wait is open while a queued task has pending ones.
pub fn sync_dependency_wait(db: &Connection, id: &str, now: f64) -> Result<(), CoreError> {
    let queued = read_task(db, id)
        .map_err(|e| internal(e.0))?
        .is_some_and(|t| t["state"] == "queued");
    let waiting = queued && !pending_work_dependencies(db, id)?.is_empty();
    set_work_wait(db, id, Wait::Dependency, waiting, now)
}

/// `syncDependentWaits`: after `dependency` was reviewed, re-sync every sibling that names it.
pub fn sync_dependent_waits(db: &Connection, dependency: &str, now: f64) -> Result<(), CoreError> {
    let Some(work) = get_work(db, dependency).map_err(|e| internal(e.0))? else {
        return Ok(());
    };
    let root = work["rootId"].as_str().unwrap_or_default();
    let mut statement = db
        .prepare("SELECT task_id,dependencies FROM work_nodes WHERE root_id=?")
        .map_err(internal)?;
    let rows = statement
        .query_map([root], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    for (task_id, dependencies) in rows {
        let names: Vec<String> = serde_json::from_str(&dependencies).map_err(internal)?;
        if names.iter().any(|name| name == dependency) {
            sync_dependency_wait(db, &task_id, now)?;
        }
    }
    Ok(())
}

/// The refusal text for a revision that moved.
pub fn changed(message: &str, task: &Value) -> CoreError {
    CoreError::new(Code::Conflict, message).data(
        json!({"task": task})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests;
