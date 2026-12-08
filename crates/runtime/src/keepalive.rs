//! File-lock heartbeats (design §3.2 "Lock heartbeat").
//!
//! File locks under `orca/` go stale after 120 s without a change to their mtime. A loop that
//! holds one through a long tick registers it here, and a dedicated timer task refreshes every
//! held lock every 30 s. The timer does not run inside any tick, so a slow tick cannot starve it.
use std::{
    collections::HashMap,
    fs::OpenOptions,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio_util::sync::CancellationToken;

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

    /// The timer task: refreshes the held locks every `every` until `stop` is cancelled.
    pub(crate) async fn run(self, every: Duration, stop: CancellationToken) {
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(every) => {}
            }
            if self.is_empty() {
                continue;
            }
            let keepalives = self.clone();
            let _ = tokio::task::spawn_blocking(move || keepalives.touch_all()).await;
        }
    }
}
