//! Steering a running delegated task with its pending messages (S5.6).
//!
//! The attempt's tracker holds the one wrapper connection, so the service never writes to the
//! agent itself. [`steer_live`] posts a request into the run directory (`steer.<key>.json`,
//! 0600) and waits for the tracker, which sends the task's pending messages as one more turn
//! through the driver (`send_turn`), then marks them delivered under that turn. A request says
//! only "deliver what is pending": concurrent posts coalesce, and a message is sent once.
//!
//! Crash safety: the tracker sends first and claims after, so a crash in between leaves the
//! messages pending and the next turn delivers them again (at least once, never lost). A request
//! nobody takes in time is withdrawn and the messages wait for the next turn.
use pacer_exec::driver::{AgentDriver, Channel, SessionRef, TurnInput};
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

/// The tracker's side: sends the task's pending messages as one turn, then claims them under it.
/// `Ok` with `sent: 0` when nothing is pending (another request already took them).
pub(crate) fn deliver(
    home: &Path,
    task_id: &str,
    attempt: usize,
    session: &str,
    driver: &dyn AgentDriver,
    ch: &mut dyn Channel,
    now: f64,
) -> Result<Value, String> {
    let mut store = TaskStore::open(home).map_err(|e| e.to_string())?;
    let to = format!("task:{task_id}");
    let pending = messages::pending_for(&mut store, &to).map_err(|e| e.to_string())?;
    if pending.is_empty() {
        return Ok(json!({"sent": 0}));
    }
    let task = store
        .read(task_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("unknown task {task_id}"))?;
    let n = messages::turns_for_task(&mut store, task_id).map_err(|e| e.to_string())?;
    let turn = format!("{task_id}#{attempt}.{}s", n + 1);
    let prompt = pacer_lifecycle::message_turn::render_live_prompt(&mut store, &task, &pending)
        .map_err(|e| e.to_string())?;
    driver
        .send_turn(
            ch,
            &SessionRef {
                id: session.to_owned(),
            },
            &TurnInput { text: prompt },
        )
        .map_err(|e| e.to_string())?;
    let ids: Vec<String> = pending
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    let claimed =
        messages::claim_by_ids(&mut store, &to, &ids, &turn, now).map_err(|e| e.to_string())?;
    let root = messages::root_of(&mut store, &to).map_err(|e| e.to_string())?;
    let row = messages::TurnRow {
        id: &turn,
        task_id,
        root_id: &root,
        at: now,
    };
    // The ledger counts the turn against the tree's cap; it ended when it was sent.
    if messages::record_turn(&mut store, &row).is_ok() {
        let _ = messages::end_turn(&mut store, &turn, "steered", now);
    }
    Ok(json!({"sent": claimed.len(), "turn": turn}))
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
}
