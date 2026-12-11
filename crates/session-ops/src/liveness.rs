//! Terminal liveness events (`terminalLivenessChanges` and `terminalLivenessEvents` in
//! `src/terminal/workspace.ts`). The service's `terminal-liveness` loop calls
//! [`terminal_liveness_events`] on a short cadence so a shell that exits reaches `/v3/events`
//! even when no client polls `terminal.list`.
//!
//! There is no in-memory baseline: every check compares the registry against the on-disk
//! `published.json` marker beside each record, so a restarted service, another front door or a
//! mutation on the request path all see the same state. A marker advances only after its event
//! reached the outbox, so a failed publish is retried by the next check.
use crate::terminals::{read_stored, root, terminal_id};
use pacer_foundation::{
    Ctx,
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use pacer_js_json::quoted;
use pacer_sessions::run::read_run;
use serde_json::{Map, Value, json};
use std::{fs, path::PathBuf, time::Duration};

/// The registry lock every terminal mutation holds.
pub(crate) const LOCK: &str = "terminal-registry";

pub(crate) fn marker_path(ctx: &Ctx, id: &str) -> PathBuf {
    root(ctx).join(id).join("published.json")
}

/// `readMarker`: `{removed:true}`, a well-formed `{live, exit, rev}`, or nothing.
fn read_marker(ctx: &Ctx, id: &str) -> Option<Value> {
    let bytes = fs::read(marker_path(ctx, id)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    if value.get("removed") == Some(&Value::Bool(true)) {
        return Some(json!({"removed": true}));
    }
    let live = value.get("live")?.as_bool()?;
    let exit = value.get("exit")?;
    if !(exit.is_null() || exit.is_number()) || !value.get("rev")?.is_number() {
        return None;
    }
    Some(json!({"live": live, "exit": exit, "rev": value["rev"]}))
}

pub(crate) fn write_marker(ctx: &Ctx, id: &str, marker: &Value) -> std::io::Result<()> {
    write_private(&marker_path(ctx, id), quoted::stringify(marker).as_bytes())
}

/// `livenessRecord`: the presentation without the host-version view. A closed, starting or
/// already exited terminal never probes a process.
fn liveness_record(ctx: &Ctx, stored: &Map<String, Value>, id: &str) -> Value {
    let dir = root(ctx).join(id);
    let run = read_run(&dir);
    let live = stored.get("state").and_then(Value::as_str) == Some("running") && run.alive;
    let state: Value = fs::read(dir.join("session.state"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    let field = |name: &str| stored.get(name).cloned().unwrap_or(Value::Null);
    json!({
        "id": id,
        "kind": field("kind"),
        "title": field("title"),
        "cwd": field("cwd"),
        "createdAt": field("createdAt"),
        "rev": field("rev"),
        "live": live,
        "exit": run.exit,
        "cols": state["cols"].as_u64().unwrap_or(120),
        "rows": state["rows"].as_u64().unwrap_or(40),
        "attach": {"ws": format!("/v3/terminals/{id}/session")},
    })
}

fn marker_for(record: &Value) -> Value {
    json!({"live": record["live"], "exit": record["exit"], "rev": record["rev"]})
}

fn terminal_event(id: &str, value: Option<&Value>) -> Value {
    let data = match value {
        Some(record) => json!({"kind": "terminal", "id": id, "value": record}),
        None => json!({"kind": "terminal", "id": id, "removed": true}),
    };
    json!({"type": "entity", "data": data})
}

/// The events one check would publish, and the markers to commit once they are published.
#[derive(Debug, Default)]
pub struct LivenessChange {
    pub events: Vec<Value>,
    pub markers: Vec<(String, Value)>,
}

fn registry_ids(ctx: &Ctx) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root(ctx)) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| terminal_id(name))
        .collect();
    ids.sort();
    ids
}

/// `terminalLivenessChanges`: compares each registry terminal (and each directory whose record
/// is gone or closed) with its marker. A first observation of a live terminal is a change.
pub fn terminal_liveness_changes(ctx: &Ctx) -> LivenessChange {
    let mut change = LivenessChange::default();
    for id in registry_ids(ctx) {
        let seen = read_marker(ctx, &id);
        match read_stored(ctx, &id) {
            Ok(stored) => {
                let record = liveness_record(ctx, &stored, &id);
                let marker = marker_for(&record);
                let same = seen.as_ref().is_some_and(|seen| {
                    seen.get("removed").is_none()
                        && seen["live"] == marker["live"]
                        && seen["exit"] == marker["exit"]
                        && seen["rev"].as_f64() == marker["rev"].as_f64()
                });
                if !same {
                    change.events.push(terminal_event(&id, Some(&record)));
                    change.markers.push((id, marker));
                }
            }
            Err(_) => {
                if seen.is_some_and(|seen| seen.get("removed").is_none()) {
                    change.events.push(terminal_event(&id, None));
                    change.markers.push((id, json!({"removed": true})));
                }
            }
        }
    }
    change
}

/// `commitTerminalMarkers`: a marker that cannot be written retries its event next check.
pub fn commit_terminal_markers(ctx: &Ctx, markers: &[(String, Value)]) {
    for (id, marker) in markers {
        let _ = write_marker(ctx, id, marker);
    }
}

/// `hasNonClosedTerminals`: any terminal whose record is readable and not closed, or whose
/// marker still says it was published as present (so a close or a lost record is announced).
pub fn has_watched_terminals(ctx: &Ctx) -> bool {
    registry_ids(ctx).iter().any(|id| {
        read_stored(ctx, id).is_ok()
            || read_marker(ctx, id).is_some_and(|seen| seen.get("removed").is_none())
    })
}

/// `terminalLivenessEvents`: one check under the registry lock, taken without waiting so a slow
/// close or a stuck holder skips this tick instead of stalling the loop. Returns the events it
/// published; nothing when there is nothing to watch, the lock is busy or the publish failed.
pub fn terminal_liveness_events(ctx: &Ctx) -> Vec<Value> {
    if let Err(error) = crate::conversation::reconcile(ctx) {
        eprintln!(
            "pacer: conversation reconciliation failed: {}",
            error.message
        );
    }
    if !has_watched_terminals(ctx) {
        return Vec::new();
    }
    let options = LockOptions {
        timeout: Duration::ZERO,
        ..LockOptions::default()
    };
    with_lock(ctx, LOCK, options, || {
        let change = terminal_liveness_changes(ctx);
        if change.events.is_empty() {
            return Vec::new();
        }
        let report = pacer_store::publish(ctx, &change.events);
        if !report.errors.is_empty() || !report.transports.contains(&"outbox") {
            return Vec::new();
        }
        commit_terminal_markers(ctx, &change.markers);
        change.events
    })
    .unwrap_or_default()
}

#[cfg(test)]
#[path = "../tests/liveness/tests.rs"]
mod tests;
