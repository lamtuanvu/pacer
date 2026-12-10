//! The `desktop-updates/admission.sqlite` transaction: file-permission, inode,
//! fence and sidecar checks, exactly as the TypeScript coordinator does them.
use crate::{
    error::{AdmissionError, denied},
    state::AdmissionState,
};
use rusqlite::{Connection, OptionalExtension, types::ValueRef};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Validates a file (or directory when `directory`) is private to the current
/// user: mode has no group/other bits and the owner is us, and it is the real
/// object (a symlink is rejected via `symlink_metadata` rather than followed).
pub(crate) fn private(path: &Path, directory: bool) -> Result<fs::Metadata, AdmissionError> {
    let m = fs::symlink_metadata(path).map_err(|_| denied())?;
    if (if directory { !m.is_dir() } else { !m.is_file() })
        || m.mode() & 0o077 != 0
        || m.uid() != nix::unistd::Uid::current().as_raw()
    {
        return Err(denied());
    }
    Ok(m)
}

fn optional_fence(tx: &rusqlite::Transaction<'_>) -> Result<Option<bool>, AdmissionError> {
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| denied())?;
    let table = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='reconciliation_fence'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(|_| denied())?
        .is_some();
    if version == 0 {
        if table {
            return Err(denied());
        }
        return Ok(None);
    }
    if version != 1 || !table {
        return Err(denied());
    }
    let has_tx: Option<bool> = tx
        .query_row(
            "SELECT epoch, transaction_id, pid, boot_id, birth FROM reconciliation_fence WHERE id = 1",
            [],
            |r| {
                let epoch = match r.get_ref(0)? {
                    ValueRef::Integer(n) if (0..=9_007_199_254_740_991).contains(&n) => n,
                    _ => return Ok(None),
                };
                let _ = epoch;
                match r.get_ref(1)? {
                    ValueRef::Null => {
                        let clean = matches!(r.get_ref(2)?, ValueRef::Null)
                            && matches!(r.get_ref(3)?, ValueRef::Null)
                            && matches!(r.get_ref(4)?, ValueRef::Null);
                        Ok(clean.then_some(false))
                    }
                    ValueRef::Text(tx_id) if !tx_id.is_empty() && std::str::from_utf8(tx_id).is_ok() => {
                        let pid_ok = matches!(
                            r.get_ref(2)?,
                            ValueRef::Integer(n) if (1..=9_007_199_254_740_991).contains(&n)
                        );
                        let boot_ok = matches!(
                            r.get_ref(3)?,
                            ValueRef::Text(b) if !b.is_empty() && std::str::from_utf8(b).is_ok()
                        );
                        let birth_ok = matches!(
                            r.get_ref(4)?,
                            ValueRef::Text(b) if !b.is_empty() && std::str::from_utf8(b).is_ok()
                        );
                        Ok((pid_ok && boot_ok && birth_ok).then_some(true))
                    }
                    _ => Ok(None),
                }
            },
        )
        .optional()
        .map_err(|_| denied())?
        .flatten();
    has_tx.map(Some).ok_or_else(denied)
}

/// Runs a mutation inside the desktop `admission.sqlite` transaction, with the
/// same file-permission, inode, fence and sidecar checks as the TS coordinator.
pub(crate) fn mutate<T>(
    home: &Path,
    action: impl FnOnce(&mut AdmissionState, bool) -> Result<T, AdmissionError>,
) -> Result<T, AdmissionError> {
    run(home, true, action)
}

/// Reads the state under the same transaction and checks without creating or
/// rewriting anything. `None` when no admission database exists yet.
pub(crate) fn inspect<T>(
    home: &Path,
    action: impl FnOnce(&AdmissionState, bool) -> Result<T, AdmissionError>,
) -> Result<Option<T>, AdmissionError> {
    match fs::symlink_metadata(home.join("desktop-updates/admission.sqlite")) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(denied()),
    }
    run(home, false, |state, fence| action(state, fence)).map(Some)
}

fn run<T>(
    home: &Path,
    write: bool,
    action: impl FnOnce(&mut AdmissionState, bool) -> Result<T, AdmissionError>,
) -> Result<T, AdmissionError> {
    let dir = home.join("desktop-updates");
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(denied()),
    }
    private(&dir, true)?;
    let path = dir.join("admission.sqlite");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(file) => {
            file.sync_all().map_err(|_| denied())?;
            fs::File::open(&dir)
                .and_then(|f| f.sync_all())
                .map_err(|_| denied())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(denied()),
    }
    let pinned = private(&path, false)?;
    for suffix in ["-journal", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", path.display()));
        match fs::symlink_metadata(&p) {
            Ok(_) => {
                private(&p, false)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(denied()),
        }
    }
    // Resolve the already-checked private directory, retaining inode checks on
    // the logical state path around the transaction. SQLite NOFOLLOW also
    // rejects symlinked ancestors such as macOS /var.
    let database_path = fs::canonicalize(&dir)
        .map_err(|_| denied())?
        .join("admission.sqlite");
    let mut db = Connection::open_with_flags(
        &database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| denied())?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(|_| denied())?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(|_| denied())?;
    let current = private(&path, false)?;
    if current.dev() != pinned.dev() || current.ino() != pinned.ino() {
        return Err(denied());
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| denied())?;
    let fence = optional_fence(&tx)?;
    let admission_table = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='admission'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(|_| denied())?
        .is_some();
    let mut state = if !admission_table {
        if fence.is_some() {
            return Err(denied());
        }
        if write {
            tx.execute_batch(
                "CREATE TABLE admission (id INTEGER PRIMARY KEY CHECK (id = 1), state TEXT NOT NULL)",
            )
            .map_err(|_| denied())?;
        }
        AdmissionState::empty()
    } else {
        // Row bytes are decoded like Bun (maximal-subpart U+FFFD for invalid
        // UTF-8); non-TEXT rows reject like TS (plan §3.2). The row classification
        // and text are owned here so no `ValueRef` borrow escapes the closure.
        let value: Option<Option<String>> = tx
            .query_row("SELECT state FROM admission WHERE id=1", [], |r| {
                match r.get_ref(0)? {
                    ValueRef::Text(bytes) => Ok(Some(String::from_utf8_lossy(bytes).into_owned())),
                    ValueRef::Blob(_)
                    | ValueRef::Null
                    | ValueRef::Integer(_)
                    | ValueRef::Real(_) => Ok(None),
                }
            })
            .optional()
            .map_err(|_| denied())?;
        match value {
            Some(Some(text)) => AdmissionState::decode(&text).ok_or_else(denied)?,
            Some(None) | None => return Err(denied()),
        }
    };
    let fence_reserved = fence == Some(true);
    if !write {
        return action(&mut state, fence_reserved);
    }
    reconcile_stored(&mut state);
    let result = action(&mut state, fence_reserved)?;
    let rendered = state.render().map_err(|_| denied())?;
    tx.execute(
        "INSERT INTO admission(id,state) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET state=excluded.state",
        [rendered],
    )
    .map_err(|_| denied())?;
    let current = private(&path, false)?;
    if current.dev() != pinned.dev() || current.ino() != pinned.ino() {
        return Err(denied());
    }
    tx.commit().map_err(|_| denied())?;
    Ok(result)
}

/// Drops leases whose run directory holds a numeric `exit` receipt and an
/// `admission.complete` file naming the lease (`reconcileStored` in admission.ts).
fn reconcile_stored(state: &mut AdmissionState) {
    state.leases.retain(|lease| {
        let Some(dir) = lease.run_dir_path() else {
            return true;
        };
        if !crate::liveness::run_finished(&dir) {
            return true;
        }
        match fs::read_to_string(dir.join("admission.complete")) {
            Ok(text) => text.trim() != lease.id,
            Err(_) => true,
        }
    });
}
