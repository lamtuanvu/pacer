//! One install at a time: an advisory lock on `$PACER_HOME/locks/service-install.lock`. The
//! kernel drops it when the process ends, so a crash never leaves a stale lock.
use super::Failure;
use crate::{atomic, guard::Guard, roots::InstallRoots};
use nix::fcntl::{Flock, FlockArg};
use std::{
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

/// Held while an install runs.
pub struct Held(#[allow(dead_code)] Flock<std::fs::File>);

/// Take the lock now, or fail with a conflict.
pub fn acquire(guard: &Guard, roots: &InstallRoots) -> Result<Held, Failure> {
    acquire_for(guard, roots, Duration::ZERO)
}

/// Take the lock, waiting up to `wait` for another install to finish.
pub fn acquire_for(guard: &Guard, roots: &InstallRoots, wait: Duration) -> Result<Held, Failure> {
    let end = Instant::now() + wait;
    loop {
        match try_acquire(guard, roots) {
            Err(Failure::Conflict(_)) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

fn try_acquire(guard: &Guard, roots: &InstallRoots) -> Result<Held, Failure> {
    let dir = roots.pacer_home.join("locks");
    atomic::ensure_dir(guard, &dir, 0o700)?;
    let path = dir.join("service-install.lock");
    guard
        .check_path(&path, "lock the service install")
        .map_err(|e| Failure::NotAllowed(e.to_string()))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock)
        .map(Held)
        .map_err(|_| Failure::Conflict("setup installation is already running".into()))
}
