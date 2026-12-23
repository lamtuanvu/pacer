//! Terminal liveness events (`terminalLivenessChanges` and `terminalLivenessEvents` in
//! `src/terminal/workspace.ts`). The service's `terminal-liveness` loop calls
//! [`terminal_liveness_events`] on a short cadence so a shell that exits reaches `/v3/events`
//! even when no client polls `terminal.list`. The same scheduled pass owns native
//! takeover crash recovery, independently of any session read or attached viewer.
//!
//! There is no in-memory baseline: every check compares the registry against the on-disk
//! `published.json` marker beside each record, so a restarted service, another front door or a
//! mutation on the request path all see the same state. A marker advances only after its event
//! reached the outbox, so a failed publish is retried by the next check.
#![allow(clippy::result_large_err)]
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
    if let Err(error) = reconcile_takeovers(ctx) {
        eprintln!("pacer: takeover recovery failed: {}", error.message);
    }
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

pub(crate) const VERIFICATION: &str = "Interactive work is complete. Verify the work, run the task's acceptance check and report the result.";

/// Complete the durable hand-back intent only after the resume CAS has committed.
/// The baseline distinguishes this turn from any earlier feedback turn, including
/// when the new turn has already launched or settled before the next liveness tick.
pub(crate) fn finish_hand_back(
    ctx: &Ctx,
    store: &mut pacer_store::TaskStore,
    id: &str,
) -> Result<(), pacer_foundation::api::CoreError> {
    store
        .with_task_lock::<_, pacer_store::StoreError>(id, |locked| {
            let current = locked.read()?;
            if current["takeover"]["state"] == "handing_back" && hand_back_resumed(&current) {
                locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                    t["takeover"]["state"] = json!("ended");
                })?;
            }
            Ok(())
        })
        .map_err(takeover_error)
}

fn hand_back_resumed(task: &Value) -> bool {
    // settle removes resumeTurn after delivery. The feedback added atomically by
    // resume_turn survives that cleanup, and proves this intent was consumed.
    if task["brief"]["feedback"]
        .as_str()
        .zip(task["takeover"]["resumeFeedback"].as_str())
        .is_some_and(|(actual, expected)| {
            actual == expected || actual.starts_with(&format!("{expected}\n\n"))
        })
    {
        return true;
    }
    if task["takeover"].get("resumeBaseline").is_some() {
        return task["resumeTurn"] != task["takeover"]["resumeBaseline"];
    }
    // Older in-flight hand-backs did not record a baseline. Only their verification
    // turn, newer than takeover, can prove that the queue transition committed.
    task["resumeTurn"]["text"] == format!("Review feedback: {VERIFICATION}")
        && task["resumeTurn"]["at"]
            .as_f64()
            .zip(task["takeover"]["at"].as_f64())
            .is_some_and(|(turn, takeover)| turn >= takeover)
}

fn takeover_error(e: impl std::fmt::Display) -> pacer_foundation::api::CoreError {
    pacer_foundation::api::CoreError::new(pacer_foundation::api::Code::Internal, e.to_string())
}

/// A transition interrupt is not a user's cancellation. Keep cancellation durable
/// after the source tracker removes stopPending while settling its attempt.
pub(crate) fn user_stop(task: &Value) -> bool {
    (task["takeover"]["userStop"] == true
        && matches!(
            task["takeover"]["state"].as_str(),
            Some("starting" | "driving" | "handing_back")
        ))
        || (!task["stopPending"].is_null() && task["stopPending"]["reason"] != "takeover")
}

pub(crate) fn settle_user_stop(task: &mut Value) {
    task["state"] = json!("stopped");
    task["takeover"]["state"] = json!("ended");
    task["takeover"]["userStop"] = json!(true);
    task["result"] = json!({"status":"stopped","executor":task["takeover"]["executor"],
        "worktree":task["worktree"],"backend":"direct","report":"Stopped by user"});
    if let Some(object) = task.as_object_mut() {
        for key in ["run", "runnerPid", "stopPending"] {
            object.remove(key);
        }
    }
}

fn transition_owned(ctx: &Ctx, task: &Value) -> bool {
    let takeover = &task["takeover"];
    if ctx.now - takeover["ownerAt"].as_f64().unwrap_or(0.0) >= 60.0 {
        return false;
    }
    let Some(pid) = takeover["ownerPid"]
        .as_i64()
        .and_then(|p| i32::try_from(p).ok())
        .filter(|p| *p > 1)
    else {
        return false;
    };
    match pacer_sessions::process_evidence::Evidence::read(pid) {
        Ok(evidence) => takeover["ownerBirth"]
            .as_str()
            .is_none_or(|b| evidence.birth == b),
        // A failed process probe is not evidence of death.
        Err(_) => !matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
            Err(nix::errno::Errno::ESRCH)
        ),
    }
}

/// Startup (first scheduled tick) and periodic recovery. Reads never invoke it.
/// Run on a separate thread because the scheduled caller can itself own a Tokio runtime.
pub fn reconcile_takeovers(ctx: &Ctx) -> Result<(), pacer_foundation::api::CoreError> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(takeover_error)?
                    .block_on(recover_takeovers(ctx))
            })
            .join()
            .map_err(|_| takeover_error("takeover recovery worker panicked"))?
    })
}

async fn recover_takeovers(ctx: &Ctx) -> Result<(), pacer_foundation::api::CoreError> {
    #[cfg(feature = "test-seams")]
    if ctx
        .pacer_home
        .join(".test-takeover-recovery-pause")
        .exists()
    {
        return Ok(());
    }
    use pacer_agent_sessions::liveness::{Liveness, observe};
    use pacer_sessions::{process_evidence::Evidence, run::read_run};
    use pacer_store::{TaskFilter, TaskStore};
    use std::path::Path;
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(takeover_error)?;
    let tasks = store.list(&TaskFilter::default()).map_err(takeover_error)?;
    for task in tasks {
        if task["takeover"]["native"] != true || task["run"]["host"].is_string() {
            continue;
        }
        let state = task["takeover"]["state"].as_str().unwrap_or("");
        if !matches!(state, "starting" | "driving" | "handing_back") {
            continue;
        }
        let Some(id) = task["id"].as_str() else {
            continue;
        };
        if state != "driving" && transition_owned(ctx, &task) && !user_stop(&task) {
            continue;
        }
        if state == "handing_back" && hand_back_resumed(&task) {
            finish_hand_back(ctx, &mut store, id)?;
            continue;
        }
        // The source structured attempt must finish its driver-owned stop first.
        if state == "starting" && task["state"] == "running" && task["run"]["takeover"] != true {
            continue;
        }
        if !matches!(
            task["state"].as_str(),
            Some("running" | "stopped" | "partial")
        ) {
            continue;
        }
        let Some(dir) = task["takeover"]["dir"].as_str().map(Path::new) else {
            continue;
        };
        let run = read_run(dir);
        let seen = if dir.exists() {
            observe(ctx, dir, run.pid)?
        } else {
            Liveness::Dead
        };
        let host_live = run.alive
            && dir.join("host.launch.ready").exists()
            && run
                .pid
                .and_then(|p| i32::try_from(p).ok())
                .is_some_and(|pid| {
                    Evidence::load(&dir.join("host.identity"))
                        .ok()
                        .zip(Evidence::read(pid).ok())
                        .is_some_and(|(saved, live)| {
                            saved.birth == live.birth && saved.group == live.group
                        })
                });
        if user_stop(&task) {
            // Signal through the authenticated host only. Failed ownership/liveness
            // evidence leaves the intent pending for a later tick.
            if !matches!(seen, Liveness::Dead)
                && pacer_session_host::run_dir::stop_run(dir, 0).await.is_err()
            {
                continue;
            }
            store
                .with_task_lock::<_, pacer_store::StoreError>(id, |locked| {
                    let current = locked.read()?;
                    if current["rev"] == task["rev"] {
                        locked.update(
                            current["rev"].as_i64().unwrap_or(0),
                            ctx.now,
                            settle_user_stop,
                        )?;
                    }
                    Ok(())
                })
                .map_err(takeover_error)?;
            continue;
        }
        if state == "starting" && host_live {
            store
                .with_task_lock::<_, pacer_store::StoreError>(id, |locked| {
                    let current = locked.read()?;
                    if current["rev"] == task["rev"] {
                        locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                            if t["state"] == "stopped" {
                                t["state"] = json!("running");
                                if t["run"].is_null() {
                                    t["run"] = json!({"dir":dir,"takeover":true,
                                        "executor":task["takeover"]["executor"],
                                        "workdir":task["worktree"],
                                        "agentSession":{"id":task["takeover"]["sessionId"]}});
                                }
                            }
                            t["takeover"]["state"] = json!("driving");
                            t["runnerPid"] = json!(run.pid);
                        })?;
                    }
                    Ok(())
                })
                .map_err(takeover_error)?;
            continue;
        }
        if state == "driving" && host_live {
            continue;
        }
        if state == "handing_back" && matches!(seen, Liveness::Alive(_)) {
            // Only the authenticated host signals its children. A missing/contradictory
            // identity keeps the pending intent for another tick rather than guessing.
            if pacer_session_host::run_dir::stop_run(dir, 0).await.is_err() {
                continue;
            }
        } else if !matches!(seen, Liveness::Dead) {
            continue;
        }
        let partial = store.with_task_lock::<_, pacer_store::StoreError>(id, |locked| {
            let mut current = locked.read()?;
            if current["rev"] != task["rev"] { return Ok(None); }
            if current["state"] == "stopped" {
                // The store permits reattach then settle, not stopped -> partial.
                // Persist session ownership before settling, so a crash between these
                // writes is recovered here and never relaunched as a structured attempt.
                current = locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                    t["state"] = json!("running");
                    t["run"] = json!({"dir":dir,"takeover":true,
                        "executor":task["takeover"]["executor"]});
                })?;
            }
            let settled = locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                t["state"] = json!("partial");
                t["harnessSession"] = task["takeover"]["sessionId"].clone();
                if state != "handing_back" { t["takeover"]["state"] = json!("ended"); }
                t["result"] = json!({"status":"partial", "executor":task["takeover"]["executor"],
                    "worktree":task["worktree"], "backend":"direct", "report": if state == "handing_back" {
                        "Interactive work handed back for verification after service interruption"
                    } else { "Takeover interrupted: no live PTY host after service interruption" }});
                if let Some(m) = t.as_object_mut() {
                    for key in ["run", "runnerPid", "stopPending"] { m.remove(key); }
                }
            })?;
            Ok(Some(settled))
        }).map_err(takeover_error)?;
        if state == "handing_back"
            && let Some(partial) = partial
        {
            // Revision + resumable-state CAS makes concurrent recovery and the request
            // worker queue at most one turn. A crash before it commits retries next tick.
            if let Err(error) = pacer_lifecycle::resume_turn(
                &mut store,
                id,
                partial["rev"].as_i64().unwrap_or(0),
                &pacer_lifecycle::Turn::Feedback(VERIFICATION.into()),
                ctx.now,
            ) {
                eprintln!("pacer: takeover verification resume for {id}: {error}");
            }
            finish_hand_back(ctx, &mut store, id)?;
        }
    }
    Ok(())
}
