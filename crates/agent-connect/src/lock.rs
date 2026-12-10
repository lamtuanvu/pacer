//! The install lock: a bakery queue of one file per contender under `install-locks/`, so no
//! shared reaper lock or stale-age takeover is needed. As `src/install/lock.ts`.
use crate::fsio::Fs;
use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
use pacer_foundation::api::{Code, CoreError};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
struct Contender {
    pid: i64,
    ticket: Option<i64>,
}

static ACTIVE: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// How long a caller queues behind an existing owner; 0 is a single try.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(30);

pub fn wait_from_env() -> Duration {
    #[cfg(any(test, feature = "test-seams"))]
    if let Some(ms) = std::env::var("PACER_TEST_INSTALL_LOCK_WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    DEFAULT_WAIT
}

fn busy(wait: Duration) -> CoreError {
    CoreError::new(
        Code::Conflict,
        if wait.is_zero() {
            "the installation lock is busy"
        } else {
            "integration installation is busy; retry shortly"
        },
    )
}

fn active() -> std::sync::MutexGuard<'static, Option<HashSet<String>>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

fn contenders(fs: &Fs, dir: &PathBuf) -> Result<Vec<(String, Contender)>, CoreError> {
    let mut rows = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return Ok(rows);
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        let Some((pid, rest)) = stem.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid.parse::<i64>() else {
            continue;
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            continue;
        }
        let ours = pid == i64::from(std::process::id());
        let mut dead = ours && !active().as_ref().is_some_and(|s| s.contains(&name));
        if !dead && !ours {
            dead = matches!(kill(Pid::from_raw(pid as i32), None), Err(Errno::ESRCH));
        }
        // Every name is unique and never reused, so a dead contender can be removed without
        // racing a new owner of the same lock path.
        if dead {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        let Some(text) = fs.read_text(&entry.path())? else {
            continue;
        };
        let value: Contender = serde_json::from_str(&text).map_err(|_| {
            CoreError::new(
                Code::Conflict,
                "invalid installation lock; run pacer doctor",
            )
        })?;
        if value.pid != pid || pid <= 0 || value.ticket.is_some_and(|t| t < 1) {
            return Err(CoreError::new(
                Code::Conflict,
                "invalid installation lock; run pacer doctor",
            ));
        }
        rows.push((name, value));
    }
    Ok(rows)
}

/// Run `body` holding the lock. Waits up to `wait` behind other owners.
pub fn with_install_lock<T>(
    fs: &Fs,
    wait: Duration,
    body: impl FnOnce() -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = fs.pacer_home().join("install-locks");
    fs.private_dir(&dir)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!(
        "{}-{nanos:x}-{}.json",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let file = dir.join(&name);
    active()
        .get_or_insert_with(HashSet::new)
        .insert(name.clone());
    let release = |file: &PathBuf, name: &str| {
        if let Some(set) = active().as_mut() {
            set.remove(name);
        }
        let _ = std::fs::remove_file(file);
    };
    let pid = i64::from(std::process::id());
    let queued = (|| -> Result<(), CoreError> {
        let put = |ticket| {
            let text = serde_json::to_string(&Contender { pid, ticket }).unwrap_or_default();
            fs.write(&file, &text, None)
        };
        put(None)?;
        let ticket = contenders(fs, &dir)?
            .iter()
            .map(|(_, c)| c.ticket.unwrap_or(0))
            .max()
            .unwrap_or(0)
            + 1;
        put(Some(ticket))?;
        let deadline = Instant::now() + wait;
        while contenders(fs, &dir)?.iter().any(|(other, c)| {
            *other != name
                && c.ticket
                    .is_none_or(|t| t < ticket || (t == ticket && *other < name))
        }) {
            if Instant::now() >= deadline {
                return Err(busy(wait));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    })();
    let result = queued.and_then(|()| body());
    release(&file, &name);
    result
}
