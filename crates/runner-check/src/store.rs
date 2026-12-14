//! `state/runner-checks.json`: the last check of each runner (`readRunnerCheck`,
//! `src/core/runner-check.ts`). One read-modify-write under the `runner-checks` lock, written
//! atomically with SEC-7 modes (file 0600, folder 0700).
use pacer_foundation::{
    Ctx,
    fsutil::write_json_atomic,
    lock::{LockOptions, with_lock},
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub fn path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("state").join("runner-checks.json")
}

/// `readJson(file) ?? {}`: a missing, unreadable or non-object file starts a fresh map.
fn read(ctx: &Ctx) -> Map<String, Value> {
    std::fs::read(path(ctx))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

/// The stored check of `id`, as `{at, passed, detail}`.
#[must_use]
pub fn read_check(ctx: &Ctx, id: &str) -> Option<Value> {
    read(ctx).get(id).cloned()
}

/// Records the outcome of a check.
///
/// # Errors
/// The lock or the file cannot be written.
pub fn record(ctx: &Ctx, id: &str, passed: bool, detail: &str) -> Result<(), String> {
    let result = with_lock(ctx, "runner-checks", LockOptions::default(), || {
        let mut all = read(ctx);
        all.insert(
            id.to_owned(),
            json!({"at": pacer_jobs::store::num(ctx.now), "passed": passed, "detail": detail}),
        );
        write_json_atomic(&path(ctx), &Value::Object(all)).map_err(|e| e.to_string())
    });
    result.map_err(|e| e.to_string())?
}
