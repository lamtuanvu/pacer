//! Steering a running delegated task with its pending messages (S5.6).
//!
//! The attempt's tracker holds the one wrapper connection, so the service never writes to the
//! agent itself. [`steer_live`] posts a request into the run directory (`steer.<key>.json`,
//! 0600) and waits for the tracker, which sends the task's pending messages as one more turn
//! through the driver (`send_turn`). A request says only "deliver what is pending": concurrent
//! posts coalesce.
//!
//! Steering is conservative. It runs only for drivers in [`STEER_DRIVERS`], whose CLI is shown
//! to accept a turn while one is running and to end each turn with exactly one `TurnEnded`.
//! The messages are claimed only once the agent acknowledges the extra turn ([`acknowledged`]);
//! a refusal or silence leaves them pending, and the run's end delivers them as an ordinary
//! message turn. A crash between the send and the claim leaves them pending too (at least
//! once, never lost).
use pacer_exec::driver::DriverState;
use pacer_store::{TaskStore, messages};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq)]
pub enum SteerError {
    /// The attempt's wrapper is gone.
    AttemptGone,
    /// No tracker took the request in time; it was withdrawn.
    Unreachable,
    /// The tracker took it and could not send the turn.
    Refused(String),
    Io(String),
}

fn file(dir: &Path, key: &str, suffix: &str) -> PathBuf {
    dir.join(format!("steer.{key}.{suffix}"))
}

fn post(dir: &Path, now: f64) -> Result<String, SteerError> {
    let key = format!("{:x}{:016x}", (now * 1000.0) as u64, rand::random::<u64>());
    let body = json!({"at": now});
    let tmp = file(dir, &key, &format!("{}.tmp", std::process::id()));
    pacer_foundation::fsutil::write_private(&tmp, body.to_string().as_bytes())
        .map_err(|e| SteerError::Io(e.to_string()))?;
    std::fs::rename(&tmp, file(dir, &key, "json")).map_err(|e| SteerError::Io(e.to_string()))?;
    Ok(key)
}

fn wait_result(dir: &Path, key: &str, within: Duration) -> Option<Result<Value, String>> {
    let end = Instant::now() + within;
    loop {
        if let Some(body) = std::fs::read(file(dir, key, "result"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            let _ = std::fs::remove_file(file(dir, key, "result"));
            let _ = std::fs::remove_file(file(dir, key, "taken"));
            return Some(if body["ok"] == true {
                Ok(body)
            } else {
                Err(body["error"].as_str().unwrap_or("refused").to_owned())
            });
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Asks the live attempt in `dir` (`pid` is its wrapper) to send the task's pending messages as
/// a turn. Returns the tracker's report (`{"ok":true,"sent":n,"turn":id}`).
pub fn steer_live(dir: &Path, pid: i32, now: f64, within: Duration) -> Result<Value, SteerError> {
    if !pacer_exec::procs::wrapper_alive(pid, dir) {
        return Err(SteerError::AttemptGone);
    }
    let key = post(dir, now)?;
    match wait_result(dir, &key, within) {
        Some(Ok(body)) => Ok(body),
        Some(Err(why)) => Err(SteerError::Refused(why)),
        None => {
            if std::fs::remove_file(file(dir, &key, "json")).is_ok() {
                return Err(SteerError::Unreachable);
            }
            match wait_result(dir, &key, Duration::from_secs(10)) {
                Some(Ok(body)) => Ok(body),
                Some(Err(why)) => Err(SteerError::Refused(why)),
                None => Err(SteerError::Unreachable),
            }
        }
    }
}

/// A steer request the tracker has taken.
pub(crate) struct Pending {
    key: String,
    dir: PathBuf,
}

impl Pending {
    pub(crate) fn report(self, outcome: Result<Value, String>) {
        let body = match outcome {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v
            }
            Err(why) => json!({"ok": false, "error": why}),
        };
        let _ = pacer_foundation::fsutil::write_private(
            &file(&self.dir, &self.key, "result"),
            body.to_string().as_bytes(),
        );
    }
}

/// The steer requests posted into `dir`, each taken (renamed) by this caller alone.
pub(crate) fn take_pending(dir: &Path) -> Vec<Pending> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(key) = name
            .strip_prefix("steer.")
            .and_then(|n| n.strip_suffix(".json"))
            .filter(|k| k.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        if std::fs::rename(entry.path(), file(dir, key, "taken")).is_err() {
            continue;
        }
        out.push(Pending {
            key: key.to_owned(),
            dir: dir.to_path_buf(),
        });
    }
    out
}

/// Drivers whose harness is known to take a turn sent while another runs and to end each turn
/// with exactly one `TurnEnded`. None is listed: no driver's protocol documentation or source in
/// this repository shows that for the real CLI (the acceptance stubs do not count). A driver is
/// added here together with its acknowledgement in [`acknowledged`] and a live (CT-11) check.
pub const STEER_DRIVERS: &[&str] = &[];

/// How long the tracker waits for the agent to acknowledge a steered turn; below the requester's
/// own wait, so a silent harness is reported as a refusal rather than a timeout.
pub(crate) const ACK_WAIT: Duration = Duration::from_secs(10);

/// With a steered turn outstanding, the agent's input is closed after this much silence, so a
/// turn end that never comes cannot hold the attempt until its timeout.
pub(crate) const QUIET_CLOSE: Duration = Duration::from_secs(60);

/// Whether the tracker steers messages into a running attempt of `driver`.
pub fn enabled(driver: &str) -> bool {
    STEER_DRIVERS.contains(&driver)
}

/// Whether any driver steers: when none does, a message to a running task waits for its run's
/// end, as TypeScript does without live typing.
pub fn any_enabled() -> bool {
    !STEER_DRIVERS.is_empty()
}

/// A steered turn: the messages it carries and the ledger turn they are claimed under.
pub(crate) struct Steer {
    pub(crate) ids: Vec<String>,
    pub(crate) turn: String,
    pub(crate) prompt: String,
}

/// The task's pending messages as one turn, or `None` when nothing is pending (another request
/// already took them). Nothing is claimed yet.
pub(crate) fn prepare(home: &Path, task_id: &str, attempt: usize) -> Result<Option<Steer>, String> {
    let mut store = TaskStore::open(home).map_err(|e| e.to_string())?;
    let to = format!("task:{task_id}");
    let pending = messages::pending_for(&mut store, &to).map_err(|e| e.to_string())?;
    if pending.is_empty() {
        return Ok(None);
    }
    let task = store
        .read(task_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("unknown task {task_id}"))?;
    let n = messages::turns_for_task(&mut store, task_id).map_err(|e| e.to_string())?;
    let prompt = pacer_lifecycle::message_turn::render_live_prompt(&mut store, &task, &pending)
        .map_err(|e| e.to_string())?;
    Ok(Some(Steer {
        ids: pending
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect(),
        turn: format!("{task_id}#{attempt}.{}s", n + 1),
        prompt,
    }))
}

/// Whether the agent took the steered turn, read from the driver's fold: `Some(Ok)` accepted,
/// `Some(Err)` refused, `None` not yet. No driver has a verified acknowledgement, so every
/// driver reads `None` and an unacknowledged steer is reported as refused after [`ACK_WAIT`].
pub(crate) fn acknowledged(
    _driver: &str,
    _before: &DriverState,
    _state: &DriverState,
) -> Option<Result<(), String>> {
    None
}

/// After the acknowledgement: marks the turn's messages delivered under it and records the
/// turn, which counts against the tree's cap and ended when it was sent.
pub(crate) fn confirm(
    home: &Path,
    task_id: &str,
    steer: &Steer,
    now: f64,
) -> Result<Value, String> {
    let mut store = TaskStore::open(home).map_err(|e| e.to_string())?;
    let to = format!("task:{task_id}");
    let claimed = messages::claim_by_ids(&mut store, &to, &steer.ids, &steer.turn, now)
        .map_err(|e| e.to_string())?;
    let root = messages::root_of(&mut store, &to).map_err(|e| e.to_string())?;
    let row = messages::TurnRow {
        id: &steer.turn,
        task_id,
        root_id: &root,
        at: now,
    };
    if messages::record_turn(&mut store, &row).is_ok() {
        let _ = messages::end_turn(&mut store, &steer.turn, "steered", now);
    }
    Ok(json!({"sent": claimed.len(), "turn": steer.turn}))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn posts_are_taken_once_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let key = post(dir.path(), 1.0).unwrap();
        let _ = post(dir.path(), 1.0).unwrap();
        let taken = take_pending(dir.path());
        assert_eq!(taken.len(), 2);
        assert!(take_pending(dir.path()).is_empty());
        for p in taken {
            p.report(Ok(json!({"sent": 1})));
        }
        let got = wait_result(dir.path(), &key, Duration::from_millis(100)).unwrap();
        assert_eq!(got.unwrap()["sent"], 1);
        // Results are cleared once read.
        assert!(!file(dir.path(), &key, "result").exists());
    }

    #[test]
    fn a_post_nobody_takes_is_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let key = post(dir.path(), 1.0).unwrap();
        assert!(wait_result(dir.path(), &key, Duration::from_millis(60)).is_none());
        std::fs::remove_file(file(dir.path(), &key, "json")).unwrap();
        assert!(take_pending(dir.path()).is_empty());
    }

    #[test]
    fn foreign_names_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("steer.../x.json"), "{}").ok();
        std::fs::write(dir.path().join("steer.zz.json"), "{}").unwrap();
        assert!(take_pending(dir.path()).is_empty());
    }

    #[test]
    fn no_driver_steers_until_its_protocol_is_verified() {
        for driver in ["claude", "codex", "acp", "fake"] {
            assert!(!enabled(driver), "{driver}");
        }
        assert!(!any_enabled());
        let state = DriverState(json!({}));
        assert!(acknowledged("codex", &state, &state).is_none());
    }

    #[test]
    fn a_steer_claims_its_messages_only_when_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let id = "t-20261211-000000-abcd";
        let mut store = TaskStore::open(dir.path()).unwrap();
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": "running", "createdAt": 1.0,
                    "brief": {"goal": "g", "repo": "/r"}, "attempts": []}),
                1.0,
            )
            .unwrap();
        let to = format!("task:{id}");
        let m = messages::NewMessage {
            task_id: Some(id),
            root_id: &to,
            from: "human",
            to: &to,
            kind: "message",
            body: "also this",
            reply_to: None,
            request_id: None,
            held: false,
        };
        messages::insert(&mut store, &m, 2.0).unwrap();
        let steer = prepare(dir.path(), id, 1).unwrap().unwrap();
        assert_eq!(steer.turn, format!("{id}#1.1s"));
        assert!(steer.prompt.contains("also this"));
        // Sent but not acknowledged: still pending for the run's end.
        assert_eq!(messages::pending_for(&mut store, &to).unwrap().len(), 1);
        let report = confirm(dir.path(), id, &steer, 3.0).unwrap();
        assert_eq!(report["sent"], 1);
        assert!(messages::pending_for(&mut store, &to).unwrap().is_empty());
        assert!(prepare(dir.path(), id, 1).unwrap().is_none());
    }
}
