//! The runtime lease: `run/runtime.lock`, held with `flock` for the service's lifetime, so only
//! one process per `PACER_HOME` runs loops (design §3.2 "Ownership"; scenario Q5).
//!
//! `flock` belongs to the open file, so the kernel drops it when the holder exits however it
//! exits; there is nothing to go stale. The file itself is never deleted (deleting a lock file
//! races with a process that has just opened it); it records the holder's pid for diagnostics.
use nix::fcntl::{Flock, FlockArg};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub struct RuntimeLease {
    lock: Flock<File>,
    path: PathBuf,
}

impl std::fmt::Debug for RuntimeLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeLease")
            .field("path", &self.path)
            .finish()
    }
}

/// `$PACER_HOME/run/runtime.lock`.
pub fn lease_path(pacer_home: &Path) -> PathBuf {
    pacer_home.join("run").join("runtime.lock")
}

impl RuntimeLease {
    /// Takes the lease without waiting. `Ok(None)` when another process (or another open of
    /// the same file in this process) holds it.
    pub fn try_acquire(pacer_home: &Path) -> io::Result<Option<Self>> {
        let path = lease_path(pacer_home);
        if let Some(dir) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        let mut lock = match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => lock,
            Err((_, nix::errno::Errno::EWOULDBLOCK)) => return Ok(None),
            Err((_, errno)) => return Err(io::Error::from(errno)),
        };
        // Diagnostics only: the lock is the flock, not this text.
        lock.set_len(0)?;
        lock.write_all(format!("pid: {}\n", std::process::id()).as_bytes())?;
        Ok(Some(Self { lock, path }))
    }

    /// True when nobody holds the lease: the file is absent, or a non-blocking lock on it
    /// succeeds. Unlike `try_acquire` it creates and writes nothing, and lets go at once.
    pub fn is_free(pacer_home: &Path) -> bool {
        let Ok(file) = OpenOptions::new().read(true).open(lease_path(pacer_home)) else {
            return true;
        };
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => {
                let _ = lock.unlock();
                true
            }
            Err((_, errno)) => errno != nix::errno::Errno::EWOULDBLOCK,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Releases the lease now rather than when the value is dropped.
    pub fn release(self) {
        let _ = self.lock.unlock();
    }
}
