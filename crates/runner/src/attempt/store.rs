//! Task-record writes of the attempt runner: one current-state update at a time, no caller CAS
//! (the attempt owns the record while it runs; the answer and stop ops write other keys).
use pacer_lifecycle::AdmissionState;
use serde_json::Value;
use std::path::Path;

/// Applies `mutate` to the current task record. Failures are returned so settle can retry.
pub(super) fn try_update(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl FnOnce(&mut Value),
) -> Result<Value, String> {
    let mut state = AdmissionState::open(home).map_err(|e| e.0)?;
    state
        .tasks
        .update_current(id, now, |task| {
            mutate(task);
            Ok(())
        })
        .map_err(|e| e.to_string())
}

/// `try_update` for progress-only writes that may be dropped when the store is busy.
pub(super) fn update(home: &Path, id: &str, now: f64, mutate: impl FnOnce(&mut Value)) {
    let _ = try_update(home, id, now, mutate);
}

pub(super) fn read(home: &Path, id: &str) -> Option<Value> {
    AdmissionState::open(home).ok()?.read(id).ok().flatten()
}

/// The settle write: `mutate` and the usage row `after` it commit in one transaction (R43a).
pub(super) fn settle_write(
    home: &Path,
    id: &str,
    now: f64,
    mutate: impl FnOnce(&mut Value),
    after: impl FnOnce(&rusqlite::Connection, &Value) -> Result<(), pacer_store::StoreError>,
) -> Result<Value, String> {
    let mut state = AdmissionState::open(home).map_err(|e| e.0)?;
    let current = state
        .tasks
        .read(id)
        .map_err(|e| e.to_string())?
        .ok_or("task is gone")?;
    let rev = current["rev"].as_i64().unwrap_or(0);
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
            after,
        )
        .map_err(|e| e.to_string())
}
