//! Task-record writes of the attempt runner. Every write re-reads the current record and
//! retries a bounded number of times, so a concurrent writer (a stop, an ask, a label edit)
//! never makes the attempt give up silently.
use pacer_lifecycle::AdmissionState;
use serde_json::Value;
use std::{path::Path, time::Duration};

const TRIES: usize = 8;

fn backoff(n: usize) {
    std::thread::sleep(Duration::from_millis(50 * (n as u64 + 1)));
}

/// Applies `mutate` to the current task record, retrying on a conflict or a busy store.
pub(crate) fn try_update(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl Fn(&mut Value),
) -> Result<Value, String> {
    let mut last = String::new();
    for n in 0..TRIES {
        let attempt = AdmissionState::open(home)
            .map_err(|e| e.0)
            .and_then(|mut state| {
                state
                    .tasks
                    .update_current(id, now, |task| {
                        mutate(task);
                        Ok(())
                    })
                    .map_err(|e| e.to_string())
            });
        match attempt {
            Ok(task) => return Ok(task),
            Err(e) => last = e,
        }
        backoff(n);
    }
    eprintln!("pacer: the record write of task {id} gave up after {TRIES} tries: {last}");
    Err(last)
}

/// A write that only reports progress: a dropped one costs nothing.
pub(crate) fn update(home: &Path, id: &str, now: f64, mutate: impl Fn(&mut Value)) {
    let _ = try_update(home, id, now, mutate);
}

pub(crate) fn read(home: &Path, id: &str) -> Option<Value> {
    AdmissionState::open(home).ok()?.read(id).ok().flatten()
}

/// The settle write: `mutate` and the usage row `after` it commit in one transaction (R43a).
/// A lost compare-and-swap re-reads and applies `mutate` again to the new record, so a stop
/// that lands mid-settle wins. `between` runs after the read and before the write (a test
/// seam; production passes a no-op).
pub(crate) fn settle_write(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl Fn(&mut Value),
    after: impl Fn(&rusqlite::Connection, &Value) -> Result<(), pacer_store::StoreError>,
    between: &dyn Fn(usize),
) -> Result<Value, String> {
    let mut last = String::new();
    for n in 0..TRIES {
        let attempt = (|| {
            let mut state = AdmissionState::open(home).map_err(|e| e.0)?;
            let current = state
                .tasks
                .read(id)
                .map_err(|e| e.to_string())?
                .ok_or("task is gone")?;
            let rev = current["rev"].as_i64().unwrap_or(0);
            between(n);
            state
                .tasks
                .update_admitted_then(
                    id,
                    rev,
                    now,
                    |_, t| {
                        mutate(t);
                        Ok(())
                    },
                    &after,
                )
                .map_err(|e| e.to_string())
        })();
        match attempt {
            Ok(task) => return Ok(task),
            Err(e) => last = e,
        }
        backoff(n);
    }
    Err(last)
}
