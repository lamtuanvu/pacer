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

/// A steered turn sent and not yet acknowledged. `pending` is the requester, until it is
/// answered: a steer that outlives [`ACK_WAIT`] is reported as refused but still watched, so an
/// acknowledgement that comes late claims its messages instead of sending them twice.
pub(crate) struct InFlight {
    pending: Option<Pending>,
    steer: Steer,
    before: DriverState,
    sent: Instant,
}

/// The tracker's steering bookkeeping, kept apart from its loop so each rule is tested.
#[derive(Default)]
pub(crate) struct Book {
    /// Acknowledged steered turns whose ends are still to come.
    steers: usize,
    /// When a turn end was taken by a steered turn and no close followed.
    held_since: Option<Instant>,
    in_flight: Option<InFlight>,
}

impl Book {
    /// One steered turn at a time: a new request waits until the last is settled.
    pub(crate) fn busy(&self) -> bool {
        self.in_flight.is_some()
    }

    pub(crate) fn sent(
        &mut self,
        pending: Pending,
        steer: Steer,
        before: DriverState,
        now: Instant,
    ) {
        self.in_flight = Some(InFlight {
            pending: Some(pending),
            steer,
            before,
            sent: now,
        });
    }

    /// A `TurnEnded`: `true` when it ends the attempt's input, `false` when an acknowledged
    /// steered turn is still to come.
    pub(crate) fn turn_ended(&mut self, now: Instant) -> bool {
        if self.steers > 0 {
            self.steers -= 1;
            self.held_since = Some(now);
            return false;
        }
        self.held_since = None;
        true
    }

    /// A turn end was held for a steered turn whose own end has not come in [`QUIET_CLOSE`] of
    /// silence: input closes so the attempt does not wait for its timeout.
    pub(crate) fn quiet_close(&self, now: Instant, last_output: Instant) -> bool {
        self.held_since
            .is_some_and(|h| now.saturating_duration_since(h) >= QUIET_CLOSE)
            && now.saturating_duration_since(last_output) >= QUIET_CLOSE
    }

    /// Input closed or the attempt is stopping: a steer still awaiting its acknowledgement is
    /// refused (its messages stay pending for the run's end), returned for the caller to answer.
    /// A late steer already answered is dropped: if the agent did take it, the run's end
    /// delivers its messages once more (at least once, never lost).
    pub(crate) fn closed(&mut self) -> Option<Pending> {
        self.steers = 0;
        self.held_since = None;
        self.in_flight.take().and_then(|f| f.pending)
    }

    /// Reads the acknowledgement of the steer in flight. `Some` when it is settled: the
    /// requester (if still waiting), the steer, and whether the agent took it. Past
    /// [`ACK_WAIT`] the requester is told it was refused, and the steer is kept in case the
    /// acknowledgement comes late.
    pub(crate) fn poll_ack(
        &mut self,
        now: Instant,
        ack: impl FnOnce(&DriverState) -> Option<Result<(), String>>,
    ) -> Option<(Option<Pending>, Steer, Result<(), String>)> {
        let flight = self.in_flight.as_mut()?;
        match ack(&flight.before) {
            Some(result) => {
                let flight = self.in_flight.take()?;
                if result.is_ok() {
                    self.steers += 1;
                }
                Some((flight.pending, flight.steer, result))
            }
            None => {
                if now.saturating_duration_since(flight.sent) >= ACK_WAIT
                    && let Some(pending) = flight.pending.take()
                {
                    pending.report(Err("the agent did not acknowledge the turn".to_owned()));
                }
                None
            }
        }
    }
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

    fn steer() -> Steer {
        Steer {
            ids: vec!["m1".into()],
            turn: "t#1.1s".into(),
            prompt: "p".into(),
        }
    }

    fn requested(dir: &Path) -> (String, Pending) {
        let key = post(dir, 1.0).unwrap();
        (key, take_pending(dir).pop().unwrap())
    }

    #[test]
    fn a_single_steered_turn_whose_end_never_comes_closes_after_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = Book::default();
        let t0 = Instant::now();
        let (_, pending) = requested(dir.path());
        book.sent(pending, steer(), DriverState::default(), t0);
        let (_, _, ack) = book.poll_ack(t0, |_| Some(Ok(()))).unwrap();
        assert!(ack.is_ok());
        // The attempt's own turn ends: held for the steered one.
        assert!(!book.turn_ended(t0));
        assert!(!book.quiet_close(t0 + QUIET_CLOSE / 2, t0));
        assert!(book.quiet_close(t0 + QUIET_CLOSE, t0));
        // Output since keeps it open.
        assert!(!book.quiet_close(t0 + QUIET_CLOSE, t0 + QUIET_CLOSE / 2));
        // The steered turn's end closes as usual.
        assert!(book.turn_ended(t0 + QUIET_CLOSE / 2));
        assert!(!book.quiet_close(t0 + QUIET_CLOSE * 2, t0));
    }

    #[test]
    fn closing_input_refuses_a_steer_awaiting_its_acknowledgement() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = Book::default();
        let (key, pending) = requested(dir.path());
        book.sent(pending, steer(), DriverState::default(), Instant::now());
        assert!(book.turn_ended(Instant::now()), "no steer was acknowledged");
        let refused = book.closed().unwrap();
        refused.report(Err("attempt is ending".into()));
        assert!(!book.busy());
        let got = wait_result(dir.path(), &key, Duration::from_millis(200)).unwrap();
        assert_eq!(got.unwrap_err(), "attempt is ending");
        // Nothing is left to acknowledge.
        assert!(book.poll_ack(Instant::now(), |_| Some(Ok(()))).is_none());
    }

    #[test]
    fn a_late_acknowledgement_claims_instead_of_sending_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = Book::default();
        let t0 = Instant::now();
        let (key, pending) = requested(dir.path());
        book.sent(pending, steer(), DriverState::default(), t0);
        assert!(book.poll_ack(t0 + ACK_WAIT / 2, |_| None).is_none());
        // Past the wait the requester hears "refused" ...
        assert!(book.poll_ack(t0 + ACK_WAIT, |_| None).is_none());
        let got = wait_result(dir.path(), &key, Duration::from_millis(200)).unwrap();
        assert!(got.is_err());
        // ... and the steer is still watched: a late acknowledgement settles it, to be claimed
        // by the caller, with nobody left to answer.
        assert!(book.busy());
        let (requester, late, ack) = book.poll_ack(t0 + ACK_WAIT * 2, |_| Some(Ok(()))).unwrap();
        assert!(requester.is_none() && ack.is_ok());
        assert_eq!(late.turn, "t#1.1s");
        assert!(!book.turn_ended(t0), "the late steer's turn end is awaited");
        // A late steer still unacknowledged when input closes is dropped: at least once.
        let (_, pending) = requested(dir.path());
        book.sent(pending, steer(), DriverState::default(), t0);
        let _ = book.poll_ack(t0 + ACK_WAIT, |_| None);
        assert!(book.closed().is_none());
        assert!(!book.busy());
    }
}
