//! File-lock heartbeats (design §3.2 "Lock heartbeat").
//!
//! File locks under `orca/` go stale after 120 s without a change to their mtime. A loop that
//! holds one through a long tick registers it here, and a dedicated timer thread refreshes every
//! held lock every 30 s. The timer runs on its own thread, not inside any tick or on the blocking pool, so neither a slow tick nor a busy pool can starve it.
use std::{
    collections::HashMap,
    fs::OpenOptions,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, SystemTime},
};

/// The set of lock files to keep fresh. Cloning shares the set.
#[derive(Clone, Default)]
pub struct KeepAlives {
    held: Arc<Mutex<HashMap<u64, PathBuf>>>,
    next: Arc<AtomicU64>,
}

/// Removes its path from the set when dropped. Drop it before releasing the lock.
pub struct KeepAlive {
    id: u64,
    held: Arc<Mutex<HashMap<u64, PathBuf>>>,
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        lock(&self.held).remove(&self.id);
    }
}

fn lock(held: &Mutex<HashMap<u64, PathBuf>>) -> MutexGuard<'_, HashMap<u64, PathBuf>> {
    held.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl KeepAlives {
    pub fn hold(&self, path: PathBuf) -> KeepAlive {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.held).insert(id, path);
        KeepAlive {
            id,
            held: self.held.clone(),
        }
    }

    pub fn len(&self) -> usize {
        lock(&self.held).len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sets the mtime of every held lock file that still exists to now. Never creates a file.
    /// Returns how many were refreshed. Blocking: call it from the blocking pool.
    pub fn touch_all(&self) -> usize {
        let paths: Vec<PathBuf> = lock(&self.held).values().cloned().collect();
        let now = SystemTime::now();
        paths
            .iter()
            .filter(|path| {
                OpenOptions::new()
                    .write(true)
                    .open(path)
                    .and_then(|file| file.set_modified(now))
                    .is_ok()
            })
            .count()
    }

    /// Starts the timer on a dedicated thread, off the blocking pool: a pool saturated by hung
    /// ticks or requests must not delay the refresh (a lock goes stale after 120 s). The
    /// thread ends when the returned handle is dropped or stopped; it is never joined, because
    /// a touch can hang on a dead mount and shutdown must not wait for it.
    pub(crate) fn spawn_timer(&self, every: Duration) -> KeepAliveTimer {
        let (stop, signal) = mpsc::channel::<()>();
        let keepalives = self.clone();
        let started = std::thread::Builder::new()
            .name("pacer-keepalive".into())
            .spawn(move || {
                // A message or a dropped sender both mean stop; only a timeout means touch.
                while let Err(mpsc::RecvTimeoutError::Timeout) = signal.recv_timeout(every) {
                    if !keepalives.is_empty() {
                        keepalives.touch_all();
                    }
                }
            });
        if let Err(error) = &started {
            eprintln!("pacer: lock keep-alive thread did not start: {error}");
        }
        KeepAliveTimer { _stop: stop }
    }
}

/// Stops the keep-alive thread when dropped.
pub(crate) struct KeepAliveTimer {
    _stop: mpsc::Sender<()>,
}
