//! The read-only task store connection behind `openReadOnlyStore`
//! (`src/dispatch/readonly.ts`): no DDL, no journal mode, no legacy import, and
//! no file created.
//!
//! A WAL-mode store needs `-wal` and `-shm` to be read normally, and SQLite
//! creates them when `state/` is writable (or fails the first read when it is
//! not). A WAL-mode store whose WAL is absent or empty has nothing to miss, so
//! when either file is absent it is opened `immutable`. Otherwise the plain
//! open and its first read run first, and a WAL-mode store with an empty WAL
//! falls back to `immutable` if either fails. The one file SQLite may still
//! create is `-shm` beside a WAL with content whose index was removed.
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

/// An open read-only store and its table names.
pub struct ReadOnlyConnection {
    pub db: Connection,
    pub tables: HashSet<String>,
    /// Opened `immutable`: a snapshot that cannot observe a later write, so
    /// such a handle should be short-lived.
    pub immutable: bool,
}

/// Which step failed: opening the store, or its first read.
#[derive(Debug, thiserror::Error)]
pub enum ReadOnlyError {
    #[error("read-only task store could not be opened: {0}")]
    Open(rusqlite::Error),
    #[error("read-only task store could not be read: {0}")]
    Read(rusqlite::Error),
}

/// The names of the store's tables.
pub fn read_tables(db: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = db.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
    let names = stmt.query_map([], |row| row.get::<_, String>(0))?;
    names.collect()
}

/// The database header says WAL mode (read version 2). Closing any descriptor
/// on a file releases every POSIX lock this process holds on it, SQLite's
/// included, so this runs only while `-wal` or `-shm` is absent: no WAL
/// connection, here or elsewhere, has the store open then.
fn wal_mode(path: &Path) -> bool {
    let mut header = [0u8; 20];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header.starts_with(b"SQLite format 3\0") && header[19] == 2)
}

/// `file:` URI text for `path`: `%`, `?` and `#` are escaped.
fn uri_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23")
}

fn attempt(
    target: &str,
    flags: OpenFlags,
    immutable: bool,
) -> Result<ReadOnlyConnection, ReadOnlyError> {
    let db = Connection::open_with_flags(target, flags).map_err(ReadOnlyError::Open)?;
    // rusqlite waits up to 5 s on a locked store; Bun's reader fails at once.
    db.busy_timeout(std::time::Duration::ZERO)
        .map_err(ReadOnlyError::Open)?;
    db.execute_batch("PRAGMA query_only = ON")
        .map_err(ReadOnlyError::Open)?;
    let tables = read_tables(&db).map_err(ReadOnlyError::Read)?;
    Ok(ReadOnlyConnection {
        db,
        tables,
        immutable,
    })
}

/// Opens `path` read-only; `Ok(None)` when it does not exist.
pub fn open_read_only(path: &Path) -> Result<Option<ReadOnlyConnection>, ReadOnlyError> {
    // A link is not "missing": it reaches the open below, which refuses it.
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(None);
    }
    let resolved = crate::db_open::unfollowed(path).map_err(ReadOnlyError::Open)?;
    let path = resolved.as_path();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let sidecar = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::fs::metadata(name).ok()
    };
    let wal = sidecar("-wal");
    let sidecar_missing = wal.is_none() || sidecar("-shm").is_none();
    let empty_wal =
        wal.as_ref().is_none_or(|m| m.len() == 0) && (!sidecar_missing || wal_mode(path));
    let immutable = || {
        let uri = format!("file:{}?mode=ro&immutable=1", uri_path(path));
        attempt(&uri, flags | OpenFlags::SQLITE_OPEN_URI, true)
    };
    if empty_wal && sidecar_missing {
        return immutable().map(Some);
    }
    match attempt(&path.to_string_lossy(), flags, false) {
        Ok(store) => Ok(Some(store)),
        Err(_) if empty_wal => immutable().map(Some),
        Err(error) => Err(error),
    }
}

/// Whether a workflow could hold a task: a step or a run's conflict names one of
/// `ids`, or, with no ids, any run is still going. Reads only, so a request that
/// is then refused leaves the store as it was.
pub fn workflow_involved(home: &Path, ids: Option<&[String]>) -> Result<bool, ReadOnlyError> {
    let Some(store) = open_read_only(&home.join("state/tasks.db"))? else {
        return Ok(false);
    };
    if !store.tables.contains("workflow_runs") || !store.tables.contains("workflow_steps") {
        return Ok(false);
    }
    let exists = |sql: &str, id: Option<&String>| {
        store
            .db
            .query_row(sql, rusqlite::params_from_iter(id), |r| r.get::<_, bool>(0))
            .map_err(ReadOnlyError::Read)
    };
    let Some(ids) = ids else {
        return exists(
            "SELECT EXISTS (SELECT 1 FROM workflow_runs WHERE status IN ('running', 'waiting'))",
            None,
        );
    };
    for id in ids {
        if exists(
            "SELECT EXISTS (SELECT 1 FROM workflow_steps WHERE task_id = ?1)
                 OR EXISTS (SELECT 1 FROM workflow_runs WHERE instr(conflict, ?1) > 0)",
            Some(id),
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "read_only/tests.rs"]
mod tests;
