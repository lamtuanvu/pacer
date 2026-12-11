//! Pause expiry (`src/link/pump.ts:256-267`, S6). It does not depend on a status refresh: a
//! failing provider must still clear an expired pause for clients.
use pacer_foundation::{Ctx, fsutil};
use pacer_store::{PublishReport, publish};
use serde_json::{Value, json};
use std::{fs, io};

fn path(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home.join("state").join("pause.json")
}

/// Publishes `pause {removed:true}` when `state/pause.json` has a finite `until` in the past,
/// then removes the file, unless a new pause was written while publishing waited for the lock.
/// Returns the event when it reached the outbox.
pub fn expire(ctx: &Ctx) -> Option<Value> {
    let paused: Value = fsutil::read_json(&path(ctx))?;
    let until = paused.get("until")?.as_f64()?;
    if !until.is_finite() || until > ctx.now {
        return None;
    }
    let event = json!({"type":"pause","data":{"removed":true}});
    let report: PublishReport = publish(ctx, std::slice::from_ref(&event));
    if !report.transports.contains(&"outbox") {
        return None;
    }
    let current: Value = fsutil::read_json(&path(ctx)).unwrap_or(Value::Null);
    if current == paused {
        match fs::remove_file(path(ctx)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {}
        }
    }
    Some(event)
}
