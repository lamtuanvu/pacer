//! State-file expiry handled independently of status refresh: a failing status
//! reader must not stop an expired pause from being cleared for clients.
//! Port of the expiry block of `pumpOnce` (`src/link/pump.ts:256-267`).

use pacer_foundation::{Ctx, fsutil};
use serde_json::{Value, json};
use std::{fs, io};

fn pause_path(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home.join("state/pause.json")
}

/// An expired pause is removed under the same path check the TypeScript `resume`
/// uses: a new pause written while publication waited must not be deleted.
pub fn expired_pause(ctx: &Ctx) -> Option<Value> {
    let pause: Value = fsutil::read_json(&pause_path(ctx))?;
    let until = pause.get("until").and_then(Value::as_f64)?;
    if !until.is_finite() || until > ctx.now {
        return None;
    }
    Some(json!({"type": "pause", "data": {"removed": true}}))
}

pub fn clear_pause(ctx: &Ctx, expected: &Value) -> io::Result<()> {
    let current: Value = fsutil::read_json(&pause_path(ctx)).unwrap_or(Value::Null);
    if serde_json::to_string(&current).unwrap_or_default()
        == serde_json::to_string(expected).unwrap_or_default()
    {
        match fs::remove_file(pause_path(ctx)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    } else {
        Ok(())
    }
}

/// The host-probe marker is written only when Core's probe step succeeded.
pub fn host_probe_due(ctx: &Ctx, interval: f64) -> bool {
    let last: Option<f64> = fsutil::read_json(&ctx.pacer_home.join("state/host-probe-at.json"));
    last.is_none() || ctx.now < last.unwrap_or(0.0) || ctx.now - last.unwrap_or(0.0) >= interval
}

pub fn mark_host_probe(ctx: &Ctx) -> io::Result<()> {
    fsutil::write_json_atomic(&ctx.pacer_home.join("state/host-probe-at.json"), &ctx.now)
}
