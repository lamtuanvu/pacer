use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionError {
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
}

impl AdmissionError {
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: "conflict",
            message: message.into(),
            hint: None,
        }
    }
    pub fn conflict_hint(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            code: "conflict",
            message: message.into(),
            hint: Some(hint.into()),
        }
    }
    pub fn not_allowed(message: impl Into<String>) -> Self {
        Self {
            code: "not_allowed",
            message: message.into(),
            hint: None,
        }
    }
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_input",
            message: message.into(),
            hint: None,
        }
    }
}

impl std::fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for AdmissionError {}

fn unavailable() -> AdmissionError {
    AdmissionError::conflict_hint(
        "Desktop coordination is unavailable",
        "Retry after active coordination finishes; retain recovery state if this persists.",
    )
}

fn held() -> &'static Mutex<HashSet<PathBuf>> {
    static HELD: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashSet::new()))
}

fn missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

fn uid() -> u32 {
    nix::unistd::Uid::current().as_raw()
}

fn private_entry(path: &Path, directory: bool) -> Result<fs::Metadata, AdmissionError> {
    let stat = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    let ok_kind = if directory {
        stat.is_dir()
    } else {
        stat.is_file()
    };
    if stat.file_type().is_symlink()
        || !ok_kind
        || (stat.mode() & 0o077) != 0
        || stat.uid() != uid()
    {
        return Err(AdmissionError::not_allowed(
            "Desktop coordination state must be private and owned by the service user",
        ));
    }
    Ok(stat)
}

fn fsync_dir(path: &Path) -> Result<(), AdmissionError> {
    let f = fs::File::open(path).map_err(|_| unavailable())?;
    f.sync_all().map_err(|_| unavailable())
}

fn fsync_parents(home: &Path) -> Result<(), AdmissionError> {
    // Mirror TS: fsync ctx.pacerHome and dirname(ctx.pacerHome)
    fsync_dir(home)?;
    if let Some(parent) = home.parent() {
        fsync_dir(parent)?;
    }
    Ok(())
}

/// Short synchronous transactions only. SQLite owns the stable inode's kernel
/// lock; there is no time-based expiry, lockfile unlink, or application lock
/// takeover. Acquire logical work authorization before entity locks. This
/// physical lock is released before entity operations; callbacks must NEVER
/// await, start work, or acquire an entity lock.
pub fn with_coordinator<T>(
    home: &Path,
    f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AdmissionError>,
) -> Result<T, AdmissionError> {
    let key = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    {
        let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
        if !held.insert(key.clone()) {
            return Err(AdmissionError::conflict(
                "Nested desktop coordination transaction",
            ));
        }
    }
    let result = with_coordinator_inner(home, f);
    {
        let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
        held.remove(&key);
    }
    result
}

fn with_coordinator_inner<T>(
    home: &Path,
    f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AdmissionError>,
) -> Result<T, AdmissionError> {
    // mkdir pacerHome (recursive, 0700)
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)
        .map_err(|_| unavailable())?;
    let dir = home.join("desktop-updates");
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unavailable()),
    }
    private_entry(&dir, true)?;
    fsync_parents(home)?;

    let path = dir.join("admission.sqlite");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => {
            file.sync_all().map_err(|_| unavailable())?;
            fsync_dir(&dir)?;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unavailable()),
    }
    private_entry(&path, false)?;
    for suffix in ["-journal", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{suffix}", path.display()));
        match fs::symlink_metadata(&p) {
            Ok(_) => {
                private_entry(&p, false)?;
            }
            Err(e) if missing(&e) => {}
            Err(_) => return Err(unavailable()),
        }
    }

    // Open DB pinned to the checked directory (NOFOLLOW). Canonicalize the
    // already-checked private directory to avoid symlinked ancestors.
    let database_path = fs::canonicalize(&dir)
        .map_err(|_| unavailable())?
        .join("admission.sqlite");
    let mut db = Connection::open_with_flags(
        &database_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| unavailable())?;
    db.busy_timeout(Duration::from_millis(5000))
        .map_err(|_| unavailable())?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(|_| unavailable())?;

    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| unavailable())?;
    let result = f(&tx)?;
    tx.commit().map_err(|_| unavailable())?;
    Ok(result)
}
