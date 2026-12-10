//! The service's owner of `tasks.db` (design §3.2, §3.3).
//!
//! One writer thread owns the read-write [`TaskStore`]; every write the owner
//! runs is a closure executed there, one at a time. Four `query_only`
//! connections serve reads in parallel. A [`ChangeNotifier`] is bumped after
//! each local commit, and a watcher polls `PRAGMA data_version` every 250 ms so
//! commits from other connections and processes wake waiters too.
//!
//! The owner holds a shared lock on `state/tasks.lock` while it lives, which is
//! how the explicit recovery of a lost database knows a service owns the home.
//!
//! Only `pacer serve` installs an owner (one per home per process). Other
//! processes, and request paths whose callers still need a `TaskStore`, use a
//! short-lived `TaskStore::open` with the same pragmas; SQLite serialises them.
use crate::{StoreError, TaskStore};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, StoreError>;
type Job = Box<dyn FnOnce(&mut TaskStore) + Send>;

/// Readers in the pool (design §3.3).
pub const READERS: usize = 4;
/// How often the watcher polls `PRAGMA data_version`.
pub const DATA_VERSION_POLL: Duration = Duration::from_millis(250);

fn poisoned() -> StoreError {
    StoreError::Io(std::io::Error::other("task store owner lock poisoned"))
}

/// A monotonic change counter waiters can block on.
#[derive(Debug, Default)]
pub struct ChangeNotifier {
    seq: Mutex<u64>,
    changed: Condvar,
}

impl ChangeNotifier {
    pub fn seq(&self) -> u64 {
        *self.seq.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn bump(&self) {
        let mut seq = self.seq.lock().unwrap_or_else(|e| e.into_inner());
        *seq += 1;
        self.changed.notify_all();
    }
    /// Blocks until the counter passes `seen` or `timeout` elapses; returns the counter.
    pub fn wait_after(&self, seen: u64, timeout: Duration) -> u64 {
        let deadline = Instant::now() + timeout;
        let mut seq = self.seq.lock().unwrap_or_else(|e| e.into_inner());
        while *seq <= seen {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            seq = self
                .changed
                .wait_timeout(seq, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *seq
    }
}

struct Pool {
    idle: Mutex<Vec<Connection>>,
    returned: Condvar,
}

struct Lease<'a> {
    pool: &'a Pool,
    db: Option<Connection>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Some(db) = self.db.take() {
            self.pool
                .idle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(db);
        }
        self.pool.returned.notify_one();
    }
}

pub struct StoreOwner {
    home: PathBuf,
    jobs: Mutex<Option<mpsc::Sender<Job>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    watcher: Mutex<Option<JoinHandle<()>>>,
    stop: Arc<AtomicBool>,
    pool: Pool,
    notifier: Arc<ChangeNotifier>,
    /// The `state/tasks.db` inode the writer and readers opened.
    inode: u64,
    /// Shared lock on `state/tasks.lock` for the owner's lifetime: the
    /// explicit recovery refuses while it is held.
    _lease: Option<std::fs::File>,
}

fn reader(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(5000))?;
    db.pragma_update(None, "query_only", "ON")?;
    Ok(db)
}

impl StoreOwner {
    /// Opens the store (schema, one-time JSON import, `user_version`) and starts
    /// the writer and the `data_version` watcher.
    pub fn open(home: impl AsRef<Path>) -> Result<Arc<Self>> {
        let home = home.as_ref().to_path_buf();
        let lease = crate::task::json_import::owner_lease(&home)?;
        let mut store = TaskStore::open(&home)?;
        let inode = store.inode();
        let path = home.join("state/tasks.db");
        let idle = (0..READERS)
            .map(|_| reader(&path))
            .collect::<Result<Vec<_>>>()?;
        let notifier = Arc::new(ChangeNotifier::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (jobs, inbox) = mpsc::channel::<Job>();
        let writer_notifier = notifier.clone();
        let writer = std::thread::Builder::new()
            .name("pacer-store-writer".into())
            .spawn(move || {
                while let Ok(job) = inbox.recv() {
                    let before = changes(&mut store);
                    // A panicking job drops its reply (the caller sees the
                    // writer error) but must not stop the writer.
                    let _ =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut store)));
                    if changes(&mut store) != before {
                        writer_notifier.bump();
                    }
                }
            })?;
        let watch = reader(&path)?;
        // Read the baseline before `open` returns, so a commit right after it
        // is never folded into the watcher's first sample.
        let baseline = data_version(&watch);
        let (watch_stop, watch_notifier) = (stop.clone(), notifier.clone());
        let watcher = std::thread::Builder::new()
            .name("pacer-store-watch".into())
            .spawn(move || watch_data_version(watch, baseline, &watch_stop, &watch_notifier))?;
        Ok(Arc::new(Self {
            home,
            jobs: Mutex::new(Some(jobs)),
            writer: Mutex::new(Some(writer)),
            watcher: Mutex::new(Some(watcher)),
            stop,
            pool: Pool {
                idle: Mutex::new(idle),
                returned: Condvar::new(),
            },
            notifier,
            inode,
            _lease: lease,
        }))
    }

    /// Refuses to serve once `state/tasks.db` is not the file this owner
    /// opened: its readers would keep answering from the old file while the
    /// writer reopened the new one (or refused it).
    fn same_database(&self) -> Result<()> {
        match crate::task::file_inode(&self.home.join("state/tasks.db")) {
            Ok(inode) if inode == self.inode => Ok(()),
            Ok(_) => Err(StoreError::DatabaseReplaced),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(StoreError::DatabaseReplaced),
            Err(e) => Err(e.into()),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn notifier(&self) -> &ChangeNotifier {
        &self.notifier
    }

    /// Runs `write` on the writer thread and waits for its result. Writes are
    /// serialised; a closure should touch SQLite only.
    pub fn write<T: Send + 'static>(
        &self,
        write: impl FnOnce(&mut TaskStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.same_database()?;
        let (reply, answer) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |store| {
            let _ = reply.send(write(store));
        });
        self.jobs
            .lock()
            .map_err(|_| poisoned())?
            .as_ref()
            .ok_or_else(closed)?
            .send(job)
            .map_err(|_| closed())?;
        answer.recv().map_err(|_| closed())?
    }

    /// Runs `read` on one of the pooled `query_only` connections.
    pub fn read<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.same_database()?;
        let db = {
            let mut idle = self.pool.idle.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(db) = idle.pop() {
                    break db;
                }
                idle = self
                    .pool
                    .returned
                    .wait(idle)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        // The guard returns the connection even when `read` panics.
        let lease = Lease {
            pool: &self.pool,
            db: Some(db),
        };
        read(lease.db.as_ref().ok_or_else(poisoned)?)
    }

    /// One task record, read from the pool.
    pub fn read_task(&self, id: &str) -> Result<Option<Value>> {
        self.read(|db| record(db, id))
    }

    /// The installed owner for `home` in this process, if any. Two spellings
    /// of the same directory find the same owner.
    pub fn installed(home: &Path) -> Option<Arc<Self>> {
        owners().get(&registry_key(home)).and_then(Weak::upgrade)
    }

    /// Opens and registers the owner for `home`, or returns the one already
    /// installed. The caller keeps the `Arc` alive for the process lifetime.
    /// The registry lock is not held while the store opens (the one-time
    /// import can be long); a racing install keeps the first owner registered.
    pub fn install(home: impl AsRef<Path>) -> Result<Arc<Self>> {
        let key = registry_key(home.as_ref());
        if let Some(owner) = owners().get(&key).and_then(Weak::upgrade) {
            return Ok(owner);
        }
        let opened = Self::open(&key)?;
        let mut owners = owners();
        if let Some(owner) = owners.get(&key).and_then(Weak::upgrade) {
            drop(owners);
            return Ok(owner);
        }
        owners.insert(key, Arc::downgrade(&opened));
        Ok(opened)
    }
}

/// A task record by id from any connection (`None` for an unknown or malformed id).
pub fn record(db: &Connection, id: &str) -> Result<Option<Value>> {
    if !crate::is_task_id(id) {
        return Ok(None);
    }
    let text: Option<String> = db
        .query_row("SELECT record FROM tasks WHERE id=?", [id], |r| r.get(0))
        .optional()?;
    text.map(|text| crate::task::parse_record(&text))
        .transpose()
}

/// TypeScript `agentChecksPending` (`src/session/agents-checks.ts:27-30`): an
/// agent check of this task whose generation is ahead of the verified one
/// withholds the stored acceptance result (`src/core/task-detail.ts:146,169`).
/// No table means no checks. Fails closed: if the table cannot be read, the
/// result is withheld rather than shown.
pub fn agent_checks_pending(db: &Connection, id: &str) -> bool {
    let table = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_session_checks'",
            [],
            |_| Ok(()),
        )
        .optional();
    match table {
        Ok(None) => false,
        Ok(Some(())) => db
            .query_row(
                "SELECT 1 FROM agent_session_checks WHERE task=? AND generation>verified LIMIT 1",
                [id],
                |_| Ok(()),
            )
            .optional()
            .map_or(true, |row| row.is_some()),
        Err(_) => true,
    }
}

/// Reads one task through the installed owner's pool, or a short-lived store.
pub fn read_task(home: &Path, id: &str) -> Result<Option<Value>> {
    match StoreOwner::installed(home) {
        Some(owner) => owner.read_task(id),
        None => TaskStore::open(home)?.read(id),
    }
}

/// Runs a write on the installed owner's writer thread, or on a short-lived
/// store when no owner is installed in this process. Blocking: call it from a
/// blocking context.
pub fn write<T: Send + 'static>(
    home: &Path,
    write: impl FnOnce(&mut TaskStore) -> Result<T> + Send + 'static,
) -> Result<T> {
    match StoreOwner::installed(home) {
        Some(owner) => owner.write(write),
        None => write(&mut TaskStore::open(home)?),
    }
}

fn closed() -> StoreError {
    StoreError::Io(std::io::Error::other("task store writer stopped"))
}

/// The canonical directory, or the path as given when it cannot be resolved.
fn registry_key(home: &Path) -> PathBuf {
    std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf())
}

fn owners() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Weak<StoreOwner>>> {
    static OWNERS: LazyLock<Mutex<HashMap<PathBuf, Weak<StoreOwner>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    OWNERS.lock().unwrap_or_else(|e| e.into_inner())
}

fn changes(store: &mut TaskStore) -> i64 {
    store
        .connection()
        .and_then(|db| Ok(db.query_row("SELECT total_changes()", [], |r| r.get(0))?))
        .unwrap_or(-1)
}

fn data_version(db: &Connection) -> Option<i64> {
    db.query_row("PRAGMA data_version", [], |r| r.get(0)).ok()
}

fn watch_data_version(
    db: Connection,
    baseline: Option<i64>,
    stop: &AtomicBool,
    notifier: &ChangeNotifier,
) {
    let mut last = baseline;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(DATA_VERSION_POLL);
        let now = data_version(&db);
        if now != last {
            last = now;
            notifier.bump();
        }
    }
}

impl Drop for StoreOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Closing the channel ends the writer after the jobs already queued.
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.take();
        }
        for handle in [&self.writer, &self.watcher] {
            if let Some(handle) = handle.lock().ok().and_then(|mut h| h.take()) {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
#[path = "owner/tests.rs"]
mod tests;
