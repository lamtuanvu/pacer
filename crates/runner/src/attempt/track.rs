//! The tracker: one thread per attempt. It folds the agent's protocol, drives the done rule,
//! stop and the deadline, then settles the attempt (outcome, usage, fallback).
use super::{Inner, prepare::Ready, store};
use pacer_exec::{
    client::AttemptClient,
    driver::{
        AgentDriver, AgentEvent, DriverState, RequestKind, SessionRef, TurnInput, TurnStatus,
    },
    frames::FromWrapper,
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(250);
const DONE_GRACE: Duration = Duration::from_secs(600);
/// DROP9 and R43: the interrupt gets this long before the signals.
const STOP_GRACE_MS: u64 = 5_000;

/// What the fold of one attempt found.
#[derive(Default)]
pub(crate) struct Seen {
    pub events: Vec<AgentEvent>,
    pub ended: Option<TurnStatus>,
    pub final_text: Option<String>,
    pub limit_category: Option<String>,
    pub session: Option<String>,
    pub resume_refused: Option<String>,
    pub model: Option<String>,
    pub open: Vec<String>,
    pub timed_out: bool,
    pub stopped: bool,
    pub question_secs: f64,
    /// The wrapper ended without an exit receipt (R44).
    pub lost: bool,
    /// A stop was requested and the cleanup could not be confirmed (R46).
    pub unverified: bool,
}

/// How the tracker came to its attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// The wrapper was just started by this process.
    Fresh,
    /// A wrapper of an earlier service life: the journal is replayed from the start.
    Reattach,
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn connect(dir: &Path) -> Option<AttemptClient> {
    let start = Instant::now();
    let Ok(socket) = pacer_exec::runtime::socket_path(dir) else {
        return None;
    };
    loop {
        match AttemptClient::connect(&socket) {
            Ok(c) => return Some(c),
            Err(_) if start.elapsed() < Duration::from_secs(60) => {
                if dir.join("exit").exists() || gate_closed(dir) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
}

/// `_attempt-exec` left its marker: the wrapper died before it released the gate, so the agent
/// never ran (X3). `started` is written only after the gate opened, so it wins over the marker.
pub(crate) fn gate_closed(dir: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 8192;
    !dir.join("started").exists()
        && std::fs::File::open(dir.join("stderr")).is_ok_and(|mut f| {
            let len = f.metadata().map_or(0, |m| m.len());
            let mut bytes = Vec::new();
            f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).is_ok()
                && f.take(TAIL).read_to_end(&mut bytes).is_ok()
                && String::from_utf8_lossy(&bytes).contains("gate closed before release")
        })
}

/// The run-dir marker of a timeout the tracker acted on (E3).
pub(crate) const TIMED_OUT: &str = "timed-out";

/// How a tracker ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The outcome is committed: the slot and lease may be released.
    Committed,
    /// The wrapper could not be confirmed gone or the settle write failed: the task stays as it
    /// is, with its slot, and supervision takes it up again.
    Kept,
    /// The wrapper died at the gate and no agent ran: the lease is freed and the task stays
    /// `running` for supervision, which launches the same attempt again (R45).
    NoAgentRan,
}

/// Runs the attempt to its settle.
pub(crate) fn run(
    inner: Arc<Inner>,
    ctx: Ctx,
    task: Value,
    ready: Ready,
    client: Option<AttemptClient>,
    start: Start,
) -> Ended {
    let driver = pacer_agents::registry().get(&ready.driver);
    let mut seen = Seen::default();
    let mut exit: Option<i32> = None;
    let mut failure: Option<String> = None;
    let fault = fault(&ctx);
    let client = if fault.as_deref() == Some("connect") {
        None
    } else {
        client.or_else(|| connect(&ready.dir))
    };
    if let (Some(driver), Some(mut client)) = (driver.clone(), client) {
        let _ = client.hello(0);
        (exit, failure) = fold(
            &inner,
            &ctx,
            &ready,
            driver.as_ref(),
            &mut client,
            &mut seen,
            fault.as_deref() == Some("error"),
            start,
        );
    }
    // Whether the wrapper ended with a receipt or contact was lost (R44), the wrapper's process
    // and the agent's own group are both confirmed gone before the outcome is written and the
    // lease is freed, so a fallback never starts beside a running agent.
    if exit.is_none() {
        write_phase(&inner, &ready, "lost-contact", None);
    }
    if !ensure_stopped(&inner, &ready) || !stop_agent_group(&inner, &ready.dir, ready.pid) {
        stuck(&inner, &ctx, &ready);
        return Ended::Kept;
    }
    if exit.is_none()
        && !ready.dir.join("exit").exists()
        && gate_closed(&ready.dir)
        && !seen.stopped
    {
        return Ended::NoAgentRan;
    }
    if exit.is_none() {
        seen.lost = read(&ready.dir, "exit").trim().parse::<i32>().is_err();
    }
    // A stop that landed before the agent was given any work: no executor ran (FIX16).
    let committed = if seen.stopped && !journal_has_turn(&ready.dir) {
        super::settle::settle_stopped_without_run(&inner.home, &ready.id, Some(&ready.executor))
            .is_ok()
    } else {
        seen.unverified = false;
        let code = exit
            .or_else(|| read(&ready.dir, "exit").trim().parse().ok())
            .unwrap_or(137);
        let failure = failure.or_else(|| {
            let f = read(&ready.dir, "failure");
            (!f.is_empty()).then_some(f)
        });
        super::settle::settle(&inner, &ctx, &task, &ready, seen, code, failure.as_deref())
    };
    if committed {
        close_receipt(&ready.dir);
    }
    if committed {
        Ended::Committed
    } else {
        Ended::Kept
    }
}

/// Called once the wrapper and the agent's group are confirmed gone and the attempt's outcome
/// is committed: a wrapper that ended without writing its `exit` receipt (killed, or lost)
/// leaves the run looking unfinished to a desktop update's stored blockers (D2), so the receipt
/// TypeScript's `stopRun` writes in that case (137) is written. Written after the commit, never
/// before, so a crash or a failed settle leaves no receipt and the next supervise tick still
/// plans the attempt as lost (not finished). Atomic: the code is written to a private temporary
/// file and hard-linked to `exit`, which fails if a receipt exists, so a real receipt is never
/// replaced and an `exit` is never seen empty. Never called for an unverified stop (R46): that
/// run stays unfinished and keeps blocking. One exception to the ordering: an archived
/// directory (`<attempt>.recovered-<t>`, recovery's relaunch and requeue paths) is closed
/// right after the rename, before the commit, because planning never reads it.
pub(crate) fn close_receipt(dir: &Path) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if !dir.is_dir() || dir.join("exit").exists() {
        return;
    }
    let tmp = dir.join(format!(".exit.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(b"137")?;
            file.sync_all()
        });
    if written.is_ok() {
        let _ = std::fs::hard_link(&tmp, dir.join("exit"));
    }
    let _ = std::fs::remove_file(&tmp);
}

/// The attempt could not be confirmed stopped; the task keeps its slot. The activity line is
/// written once per attempt, not on every supervision tick.
pub(crate) fn stuck(inner: &Inner, ctx: &Ctx, r: &Ready) {
    let marker = r.dir.join(".stuck-reported");
    if marker.exists() {
        return;
    }
    let _ = std::fs::write(&marker, "");
    crate::activity::record(
        ctx,
        crate::activity::Note::WrapperStuck,
        &r.id,
        "the attempt could not be stopped; the task keeps its slot",
    );
    let _ = inner;
}

#[cfg(feature = "test-seams")]
fn fault(ctx: &Ctx) -> Option<String> {
    ctx.env.get("PACER_TEST_TRACK_FAULT").cloned()
}
#[cfg(not(feature = "test-seams"))]
fn fault(_: &Ctx) -> Option<String> {
    None
}

/// The wrapper's process is gone. Its `exit` record is written before it ends, so the record
/// alone does not say that.
fn gone(r: &Ready) -> bool {
    !pacer_exec::procs::wrapper_alive(r.pid, &r.dir)
}

fn wait_gone(r: &Ready, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if gone(r) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    gone(r)
}

/// Stops a wrapper the tracker lost contact with, interrupt first (DROP9): the stop frame, then
/// SIGTERM to the tree, then SIGKILL. True once the wrapper is confirmed gone.
pub(crate) fn ensure_stopped(inner: &Inner, r: &Ready) -> bool {
    use nix::sys::signal::Signal;
    let _ = inner;
    if gone(r) {
        return true;
    }
    // The receipt is out: the wrapper is only finishing.
    if r.dir.join("exit").exists() && wait_gone(r, 10) {
        return true;
    }
    if let Ok(socket) = pacer_exec::runtime::socket_path(&r.dir)
        && let Ok(mut client) = AttemptClient::connect(&socket)
    {
        let _ = client.hello(0);
        let _ = client.stop(STOP_GRACE_MS);
        if wait_gone(r, 12) {
            return true;
        }
    }
    pacer_exec::procs::kill_tree(r.pid, Signal::SIGTERM);
    if wait_gone(r, 5) {
        return true;
    }
    pacer_exec::procs::kill_tree(r.pid, Signal::SIGKILL);
    wait_gone(r, 5)
}

/// The agent runs in its own process group, so signalling the wrapper's group does not reach it
/// (R1-N1). With the wrapper gone, stop that group under R46's guard: only a group that provably
/// belongs to this run is signalled. True when nothing of the run is left alive.
pub(crate) fn stop_agent_group(inner: &Inner, dir: &Path, wrapper: i32) -> bool {
    use pacer_exec::orphan::{Orphan, stop_orphaned_run_seen};
    if !dir.join("child").exists() {
        // The gate never opened, or `child` was never written: no agent ran.
        return true;
    }
    let reaped = inner.reaper.ended(wrapper).is_some();
    // A group that is not ours is not this run's to stop and does not keep the run alive.
    matches!(
        // The wrapper is gone by now: nothing of the run can have been born after this moment.
        stop_orphaned_run_seen(
            dir,
            Duration::from_secs(5),
            &|| true,
            reaped,
            Some(pacer_foundation::ctx::unix_now() as i64),
        ),
        Orphan::Settled | Orphan::NotOurs
    )
}

/// A journal line that gave the agent its work: Claude's `user` message, Codex's `turn/start` or
/// ACP's `session/prompt`. The handshake lines before it are not a turn.
pub(crate) fn is_turn(line: &pacer_exec::driver::JournalLine) -> bool {
    line.dir == pacer_exec::driver::Dir::In
        && (line.msg["type"] == "user"
            || matches!(
                line.msg["method"].as_str(),
                Some("turn/start" | "session/prompt")
            ))
}

/// Whether the journal holds the turn that gave the agent its work.
pub(crate) fn journal_has_turn(dir: &Path) -> bool {
    let mut found = false;
    let mut torn = 0;
    let _ = pacer_exec::journal::each_from(
        dir,
        0,
        &mut |line| {
            found = is_turn(&line);
            !found
        },
        &mut torn,
    );
    found
}

/// The seconds without output after which a delegated task is stalled (FIX13): the strategy's
/// `execution.no_progress_min`. A `test-seams` build reads `PACER_TEST_NO_PROGRESS_S` instead.
fn no_progress_after(inner: &Inner, ctx: &Ctx) -> Option<Duration> {
    #[cfg(feature = "test-seams")]
    if let Some(secs) = ctx
        .env
        .get("PACER_TEST_NO_PROGRESS_S")
        .and_then(|v| v.parse::<f64>().ok())
    {
        return Some(Duration::from_secs_f64(secs));
    }
    let _ = ctx;
    let minutes = inner.host.strategy().ok()?["execution"]["no_progress_min"].as_f64()?;
    (minutes >= 1.0).then(|| Duration::from_secs_f64(minutes * 60.0))
}

/// A progress write only stamps the attempt it belongs to, and only while it is running: a late
/// write cannot touch a finished task or the next attempt.
fn is_this_attempt(t: &Value, attempt: usize) -> bool {
    // A record without `run.attempt` is attempt 1, as recovery reads it.
    t["state"] == "running" && t["run"]["attempt"].as_u64().unwrap_or(1) == attempt as u64
}

/// `progress.phase` (FIX14) on the record, which `current_attempt` and the attention rules read.
pub(crate) fn write_phase(inner: &Inner, r: &Ready, phase: &str, last_output: Option<f64>) {
    let now = pacer_foundation::ctx::unix_now();
    let attempt = r.attempt;
    store::update(&inner.home, &r.id, now, |t| {
        if !is_this_attempt(t, attempt) {
            return;
        }
        let stalled_at = (phase == "stalled").then_some(now);
        t["progress"] = json!({"phase": phase, "lastOutputAt": last_output,
            "lastChangeAt": null, "files": 0, "commits": 0, "logBytes": 0,
            "host": "local", "updatedAt": now, "stalledAt": stalled_at});
    });
}

#[allow(clippy::too_many_arguments)]
fn fold(
    inner: &Inner,
    ctx: &Ctx,
    r: &Ready,
    driver: &dyn AgentDriver,
    client: &mut AttemptClient,
    seen: &mut Seen,
    inject_error: bool,
    start: Start,
) -> (Option<i32>, Option<String>) {
    let mut state = DriverState(Value::Null);
    let mut sent = false;
    // A reattached attempt has been running since before this process: its deadline counts
    // from the recorded start, not from the reattach.
    let started = Instant::now()
        .checked_sub(Duration::from_secs_f64(
            (pacer_foundation::ctx::unix_now() - r.started_at).max(0.0),
        ))
        .unwrap_or_else(Instant::now);
    let _ = start;
    let mut next_poll = Instant::now();
    let mut done_at: Option<Instant> = None;
    let mut stop_sent = false;
    let mut stop_at: Option<Instant> = None;
    let (mut termed, mut killed) = (false, false);
    let mut question_since: Option<Instant> = None;
    let no_progress = no_progress_after(inner, ctx);
    let mut last_output = Instant::now();
    let mut last_output_at: Option<f64> = None;
    let mut phase = "starting";
    let mut phase_at = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .unwrap_or_else(Instant::now);
    let mut live = false;
    // S5.6: steered turns, the one awaiting its acknowledgement, and held turn ends.
    let mut book = crate::steer::Book::default();
    loop {
        let frame = match client.next(POLL) {
            Ok(f) => f,
            Err(_) => return (None, None),
        };
        match frame {
            Some(FromWrapper::Exit { code, failure }) => return (Some(code), failure),
            Some(FromWrapper::Error { code, message }) => {
                return (
                    None,
                    Some(json!({"code": code, "message": message}).to_string()),
                );
            }
            Some(FromWrapper::Live { .. }) if inject_error => {
                return (
                    None,
                    Some(json!({"code": "too_large", "message": "injected"}).to_string()),
                );
            }
            Some(FromWrapper::Live { .. }) if !live => {
                live = true;
                // The replay is over: the first turn goes out only if no earlier life sent it.
                // A stop that landed during the handshake means no turn is sent at all (R52).
                if !sent {
                    sent = true;
                    if stop_sent || stop_is_pending(inner, r) {
                        if !stop_sent {
                            seen.stopped = true;
                            let _ = client.stop(STOP_GRACE_MS);
                            stop_sent = true;
                            stop_at = Some(Instant::now());
                        }
                    } else {
                        send_first(inner, r, driver, client);
                    }
                }
                last_output = Instant::now();
                write_phase(inner, r, "starting", None);
                phase_at = Instant::now();
            }
            Some(FromWrapper::Line(line)) => {
                if is_turn(&line) {
                    // Replayed or live: the turn was sent, by this life or an earlier one.
                    sent = true;
                } else if line.dir == pacer_exec::driver::Dir::Out && live {
                    last_output = Instant::now();
                    last_output_at = Some(pacer_foundation::ctx::unix_now());
                }
                for event in driver.decode(&line, &mut state) {
                    handle(
                        inner,
                        r,
                        &event,
                        seen,
                        &mut question_since,
                        line.at as f64 / 1000.0,
                    );
                    // A turn steered in while this one ran is still to come: its end, not this
                    // one, closes the agent's input (S5.6).
                    if matches!(event, AgentEvent::TurnEnded { .. })
                        && book.turn_ended(Instant::now())
                        && seen.open.is_empty()
                        && done_at.is_none()
                    {
                        let _ = client.close();
                        done_at = Some(Instant::now());
                    }
                    seen.events.push(event);
                }
            }
            _ => {}
        }
        if Instant::now() < next_poll {
            continue;
        }
        next_poll = Instant::now() + Duration::from_millis(500);
        // R48 step 1: answers posted for an open question go to the agent from here, the one
        // holder of the wrapper connection.
        if live {
            for pending in crate::answer::take_pending(&r.dir) {
                let open = seen.open.contains(&pending.request.to_string());
                let outcome = if done_at.is_some() || stop_sent {
                    Err("attempt is ending".to_owned())
                } else if !open {
                    Err("request is not open".to_owned())
                } else {
                    pacer_agents::answer_question(
                        &r.driver,
                        client,
                        &state,
                        &pacer_exec::driver::RequestId(pending.request.clone()),
                        &pending.text,
                    )
                    .map_err(|e| e.to_string())
                };
                pending.report(outcome);
            }
            // S5.6: a message to the running task goes out as one more turn on its session, for
            // drivers that steer; its messages are claimed once the agent acknowledges it.
            for pending in crate::steer::take_pending(&r.dir) {
                let prepared = if !crate::steer::enabled(&r.driver) {
                    Err("steering is not enabled for this harness".to_owned())
                } else if book.busy() {
                    Err("a steered turn awaits its acknowledgement".to_owned())
                } else if done_at.is_some() || stop_sent {
                    Err("attempt is ending".to_owned())
                } else if !sent {
                    Err("the attempt has not started its turn".to_owned())
                } else {
                    crate::steer::prepare(&inner.home, &r.id, r.attempt)
                };
                match prepared {
                    Ok(Some(steer)) => {
                        let session = SessionRef {
                            id: read(&r.dir, "harness-session").trim().to_owned(),
                        };
                        let input = TurnInput {
                            text: steer.prompt.clone(),
                        };
                        match driver.send_turn(client, &session, &input) {
                            Ok(_) => book.sent(pending, steer, state.clone(), Instant::now()),
                            Err(error) => pending.report(Err(error.to_string())),
                        }
                    }
                    Ok(None) => pending.report(Ok(json!({"sent": 0}))),
                    Err(why) => pending.report(Err(why)),
                }
            }
        }
        // Input closed or the attempt is stopping: a steer awaiting its acknowledgement is
        // refused and its messages wait for the run's end.
        if (done_at.is_some() || stop_sent)
            && let Some(pending) = book.closed()
        {
            pending.report(Err("attempt is ending".to_owned()));
        }
        if let Some((pending, steer, ack)) = book.poll_ack(Instant::now(), |before| {
            crate::steer::acknowledged(&r.driver, before, &state)
        }) {
            let outcome = ack.and_then(|()| {
                crate::steer::confirm(
                    &inner.home,
                    &r.id,
                    &steer,
                    pacer_foundation::ctx::unix_now(),
                )
            });
            if let Some(pending) = pending {
                pending.report(outcome);
            }
        }
        // A steered turn whose end never comes: after a quiet period the input closes, so the
        // attempt ends rather than waiting for its timeout.
        if done_at.is_none()
            && seen.open.is_empty()
            && book.quiet_close(Instant::now(), last_output)
        {
            let _ = client.close();
            done_at = Some(Instant::now());
            if let Some(pending) = book.closed() {
                pending.report(Err("attempt is ending".to_owned()));
            }
        }
        // FIX13 and FIX14: the phase is written when it changes, at most once a second. A task
        // waiting on a question is not stalled, whatever its silence.
        if live {
            let stalled = question_since.is_none()
                && done_at.is_none()
                && no_progress.is_some_and(|n| last_output.elapsed() >= n);
            let next = if question_since.is_some() {
                "needs-input"
            } else if stalled {
                "stalled"
            } else if last_output_at.is_none() && started.elapsed() < Duration::from_secs(60) {
                "starting"
            } else {
                "working"
            };
            if next != phase && phase_at.elapsed() >= Duration::from_secs(1) {
                if next == "stalled" {
                    let minutes = (last_output.elapsed().as_secs() / 60).max(1);
                    crate::activity::record(
                        ctx,
                        crate::activity::Note::Stalled,
                        &r.id,
                        &format!("No progress for {minutes} min"),
                    );
                }
                phase = next;
                phase_at = Instant::now();
                write_phase(inner, r, phase, last_output_at);
            }
        }
        // Time spent waiting on a person does not count: the closed questions, plus the one
        // still open, measured from when it was asked (the journal's time, so a restart keeps it).
        let waiting =
            seen.question_secs + question_since.map_or(0.0, |s| s.elapsed().as_secs_f64());
        let deadline = Duration::from_secs_f64(r.timeout_s + waiting);
        let stop_requested = store::read(&inner.home, &r.id)
            .is_some_and(|t| t.get("stopPending").is_some_and(|v| !v.is_null()));
        let grace_over = done_at.is_some_and(|d| d.elapsed() > DONE_GRACE);
        if !stop_sent && (stop_requested || started.elapsed() > deadline || grace_over) {
            if !stop_requested && grace_over {
                // Background work is cut off; the turn itself is complete.
            } else if !stop_requested {
                seen.timed_out = true;
                // The verdict outlives this tracker: a settle that recovery makes after this
                // tracker could not finish (a wrapper slow to go, a restart) still reports a
                // timeout, not the agent's exit alone.
                let _ = pacer_foundation::fsutil::write_private(&r.dir.join(TIMED_OUT), b"");
            }
            seen.stopped = stop_requested;
            let _ = client.stop(STOP_GRACE_MS);
            stop_sent = true;
            stop_at = Some(Instant::now());
        }
        // N5: a wrapper that does not end after the stop is signalled, then given up on; the
        // caller confirms it gone before anything is freed.
        if let Some(at) = stop_at {
            use nix::sys::signal::Signal;
            let waited = at.elapsed();
            // The same wrapper, still: a pid that was reused meanwhile is not signalled.
            if waited > Duration::from_secs(15)
                && !termed
                && pacer_exec::procs::wrapper_alive(r.pid, &r.dir)
            {
                termed = true;
                pacer_exec::procs::kill_tree(r.pid, Signal::SIGTERM);
            }
            if waited > Duration::from_secs(20)
                && !killed
                && pacer_exec::procs::wrapper_alive(r.pid, &r.dir)
            {
                killed = true;
                pacer_exec::procs::kill_tree(r.pid, Signal::SIGKILL);
            }
            if waited > Duration::from_secs(30) {
                return (None, None);
            }
        }
    }
}

fn stop_is_pending(inner: &Inner, r: &Ready) -> bool {
    store::read(&inner.home, &r.id)
        .is_some_and(|t| t.get("stopPending").is_some_and(|v| !v.is_null()))
}

/// Sends the first turn, unless a stop was requested while waiting for the session id.
fn send_first(inner: &Inner, r: &Ready, driver: &dyn AgentDriver, client: &mut AttemptClient) {
    let start = Instant::now();
    let id = loop {
        let id = read(&r.dir, "harness-session");
        if !id.trim().is_empty() || start.elapsed() > Duration::from_secs(30) {
            break id.trim().to_owned();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if stop_is_pending(inner, r) {
        return;
    }
    let text = read(&r.dir, "turn.txt");
    let _ = driver.send_turn(client, &SessionRef { id }, &TurnInput { text });
}

pub(crate) fn handle(
    inner: &Inner,
    r: &Ready,
    event: &AgentEvent,
    seen: &mut Seen,
    question_since: &mut Option<Instant>,
    line_at: f64,
) {
    let now = pacer_foundation::ctx::unix_now();
    // How long ago the journal line was written: a replayed question keeps the time it has
    // already waited, so a restart cannot reset it (N4).
    let ago = Duration::from_secs_f64((now - line_at).clamp(0.0, 1.0e9));
    match event {
        AgentEvent::ResumeRefused { session_id } => {
            seen.resume_refused = Some(session_id.clone());
        }
        AgentEvent::SessionStarted { id, model, .. } => {
            seen.session = Some(id.clone());
            seen.model = model.clone();
            let attempt = r.attempt;
            store::update(&inner.home, &r.id, now, |t| {
                if !is_this_attempt(t, attempt) {
                    return;
                }
                t["harnessSession"] = json!(id);
                t["pendingAttempt"]["harnessSession"] = json!(id);
                if let Some(m) = model {
                    t["pendingAttempt"]["model"] = json!(m);
                }
            });
        }
        AgentEvent::Request { id, kind, summary } => {
            seen.open.push(id.0.to_string());
            if !matches!(kind, RequestKind::Question) {
                return;
            }
            *question_since = Instant::now()
                .checked_sub(ago)
                .or_else(|| Some(Instant::now()));
            let attempt = r.attempt;
            store::update(&inner.home, &r.id, now, |t| {
                if !is_this_attempt(t, attempt) {
                    return;
                }
                // Replaying keeps the first time the question was asked.
                if t["question"]["text"] != json!(summary) {
                    t["question"] = json!({"text": summary, "at": line_at});
                }
            });
        }
        AgentEvent::RequestResolved { id } => {
            let key = id.0.to_string();
            seen.open.retain(|o| *o != key);
            if seen.open.is_empty() {
                if let Some(since) = question_since.take() {
                    seen.question_secs += since.elapsed().saturating_sub(ago).as_secs_f64();
                }
                let attempt = r.attempt;
                store::update(&inner.home, &r.id, now, |t| {
                    if !is_this_attempt(t, attempt) {
                        return;
                    }
                    if let Some(m) = t.as_object_mut() {
                        m.remove("question");
                    }
                });
            }
        }
        AgentEvent::Retry { category, .. } => {
            if matches!(category.as_str(), "rate_limit" | "billing_error") {
                seen.limit_category = Some(category.clone());
            }
        }
        AgentEvent::TurnEnded { status, final_text } => {
            seen.ended = Some(status.clone());
            if final_text.is_some() {
                seen.final_text = final_text.clone();
            }
            if let TurnStatus::Failed { category, .. } = status
                && matches!(category.as_str(), "rate_limit" | "billing_error")
            {
                seen.limit_category = Some(category.clone());
            }
        }
        AgentEvent::Warning { category, text } => {
            let ctx = Ctx::with(
                inner.home.clone(),
                inner.home.clone(),
                Default::default(),
                now,
            );
            crate::activity::record(
                &ctx,
                crate::activity::Note::AgentWarning,
                &r.id,
                &format!("{category}: {text}"),
            );
        }
        AgentEvent::Progress { .. } | AgentEvent::Usage { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_progress_write_only_stamps_its_own_running_attempt() {
        let running = json!({"state": "running", "run": {"attempt": 2}});
        assert!(is_this_attempt(&running, 2));
        // The next attempt, or a finished task: a late write changes nothing.
        assert!(!is_this_attempt(&running, 1));
        let done = json!({"state": "done", "run": {"attempt": 2}});
        assert!(!is_this_attempt(&done, 2));
        let queued = json!({"state": "queued"});
        assert!(!is_this_attempt(&queued, 1));
    }

    #[test]
    fn a_confirmed_stop_closes_the_receipt_without_replacing_a_real_one() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let killed = tmp.path().join("killed");
        std::fs::create_dir(&killed).unwrap();
        close_receipt(&killed);
        assert_eq!(std::fs::read_to_string(killed.join("exit")).unwrap(), "137");
        let mode = std::fs::metadata(killed.join("exit"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        // Atomic: the temporary file the receipt was linked from is gone.
        let names: Vec<String> = std::fs::read_dir(&killed)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["exit".to_owned()]);
        let finished = tmp.path().join("finished");
        std::fs::create_dir(&finished).unwrap();
        std::fs::write(finished.join("exit"), "0").unwrap();
        close_receipt(&finished);
        assert_eq!(std::fs::read_to_string(finished.join("exit")).unwrap(), "0");
        // A run directory that is gone stays gone.
        close_receipt(&tmp.path().join("archived"));
        assert!(!tmp.path().join("archived").exists());
    }
}
