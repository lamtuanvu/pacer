//! Orphan scan (`src/supervisor/orphan.ts`, R46, FIX15): when a wrapper died,
//! stop the agent group it left, but only if it provably belongs to this run.
//!
//! Guards, all of which must hold before any signal:
//! - the wrapper is gone: no live process at its pid runs this run's wrapper
//!   command. A pid reused by an unrelated process does not count as the
//!   wrapper and does not stop the scan (the child checks below still decide);
//! - the recorded child is alive and its birth time lies inside the run
//!   window (after the wrapper started, not after the `child` record was
//!   written), so a pid reused by an unrelated process is not mistaken for it;
//! - every member of the group was born no earlier than the run's start.
//!
//! State Z (zombie) and E (exiting) count as dead (FIX15). A group with no
//! live member is settled.

use crate::procs::{Proc, group_exists, is_wrapper_command, table};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::Deserialize;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orphan {
    /// Nothing of this run is left alive.
    Settled,
    /// The wrapper is alive, the guard vetoed, or the process table is unreadable: no signal
    /// was sent and the run may still own the group.
    Refused,
    /// The group cannot be attributed to this run (a reused pid, a reboot, members born outside
    /// the run): it is not ours, so nothing of the run is left to stop. No signal was sent.
    NotOurs,
}

#[derive(Debug, Deserialize)]
struct Child {
    pid: i32,
    pgid: i32,
    birth: i64,
    at: i64,
}

/// Birth times come from `ps` at whole seconds.
const SLOP_S: i64 = 2;

fn run_start(dir: &Path) -> Option<i64> {
    let modified = std::fs::metadata(dir.join("pid")).ok()?.modified().ok()?;
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(secs as i64)
}

/// The files only the wrapper writes. The service's own markers and the agent's stderr are not
/// among them: they are written later, by others, and would widen the bound. One exception:
/// when a wrapper ended without a receipt, the runner closes `exit` with 137 (D2 stored
/// blockers), but only after the attempt's outcome is committed, once the wrapper and the
/// agent's group are confirmed gone. By then no orphan check runs on that directory again, so
/// the later mtime never widens a bound that is still used.
const WRAPPER_FILES: [&str; 7] = [
    "exit",
    "protocol.jsonl",
    "child",
    "started",
    "pid",
    "harness-session",
    "failure",
];

/// Where the run's last member can have been born: when the caller saw the wrapper die (its
/// reap or the moment contact was lost), else the newest write among the wrapper's own files.
fn run_ended(dir: &Path, observed: Option<i64>) -> Option<i64> {
    if observed.is_some() {
        return observed;
    }
    WRAPPER_FILES
        .iter()
        .filter_map(|n| std::fs::metadata(dir.join(n)).ok()?.modified().ok())
        .filter_map(|m| Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64))
        .max()
}

/// The leaderless-group rule (N14): the anchor is gone but members remain, and the group is
/// still this run's only if the machine has not rebooted since the run started (every process
/// is then newer than the run, so births prove nothing), no live member leads the group, and
/// every member was born inside the run: after it started and not after the wrapper ended.
/// Anything unknown refuses.
fn leaderless_is_ours(
    rows: &[Proc],
    pgid: i32,
    start: i64,
    ended: Option<i64>,
    boot: Option<i64>,
) -> bool {
    let (Some(ended), Some(boot)) = (ended, boot) else {
        return false;
    };
    if boot > start {
        return false;
    }
    let leaderless = !live(rows).any(|p| p.pgid == pgid && p.pid == pgid);
    leaderless
        && live(rows).filter(|p| p.pgid == pgid).all(|p| {
            p.birth()
                .is_some_and(|b| b >= start - SLOP_S && b <= ended + SLOP_S)
        })
}

/// A live process at the wrapper's pid is the wrapper if its command says so,
/// or if it was born no later than `limit` (the time the run's records were
/// written): the pid file names the wrapper, so whatever was born before the
/// run's own records is that wrapper however its command spells the run dir
/// (`/tmp` vs `/private/tmp`, a symlinked home, a trailing slash). Only a
/// process born after is a reused pid (R1).
fn wrapper_running(rows: &[Proc], wrapper: i32, dir: &Path, limit: Option<i64>) -> bool {
    live(rows).any(|p| {
        p.pid == wrapper
            && (is_wrapper_command(&p.command, dir)
                || limit.is_none_or(|l| p.birth().is_none_or(|b| b <= l)))
    })
}

/// How long a wrapper on its way out may take to be gone, and `ps` to answer.
const EXIT_WAIT: Duration = Duration::from_secs(5);

/// A process that is ending gives up its arguments before `ps` calls it dead (`is_dead`): until
/// then it is listed as alive with only its name, `(pacer)` on macOS and `[pacer]` on Linux. A process that
/// is starting another program can look the same, so this alone never counts as gone.
fn without_arguments(p: &Proc) -> bool {
    let command = p.command.trim();
    (command.starts_with('(') && command.ends_with(')'))
        || (command.starts_with('[') && command.ends_with(']'))
}

/// The process table once the wrapper is gone; `None` while it runs, or when `ps` says nothing. A
/// wrapper on its way out is waited for: its caller has just seen it end (`wrapper_alive` goes by
/// the command line), and a refusal here would say the attempt could not be stopped. It is known
/// by its pid and its birth, so another process at the pid is not waited for.
fn table_without_wrapper(
    table: &mut dyn FnMut() -> Option<Vec<Proc>>,
    wrapper: i32,
    dir: &Path,
    limit: Option<i64>,
) -> Option<Vec<Proc>> {
    let end = Instant::now() + EXIT_WAIT;
    let mut leaving: Option<String> = None;
    loop {
        if let Some(rows) = table() {
            let Some(at_pid) = live(&rows).find(|p| p.pid == wrapper) else {
                return Some(rows);
            };
            if leaving.as_ref().is_some_and(|born| *born != at_pid.lstart)
                || !wrapper_running(&rows, wrapper, dir, limit)
            {
                return Some(rows);
            }
            if !without_arguments(at_pid) {
                return None;
            }
            leaving.get_or_insert_with(|| at_pid.lstart.clone());
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn live(rows: &[Proc]) -> impl Iterator<Item = &Proc> {
    rows.iter().filter(|p| !p.is_dead())
}

/// Whether the recorded group is this run's. `Some(anchor)` when it is (the anchor's `lstart`
/// when the recorded child is still alive, `None` for a leaderless group); `None` when it cannot
/// be attributed. The recorded child anchors the group to this run. When it is gone but members
/// remain (the agent exited and left background tools in its group), the leaderless rule decides
/// (N14).
fn attribute(
    rows: &[Proc],
    child: &Child,
    start: i64,
    dir: &Path,
    observed: Option<i64>,
) -> Option<Option<String>> {
    let in_window = |birth: i64| birth >= start - SLOP_S && birth <= child.at + SLOP_S;
    match live(rows).find(|p| p.pid == child.pid && p.pgid == child.pgid) {
        Some(anchor) => {
            // Same birth as recorded, and inside the run's window: a pid reused by another
            // process fails one or the other.
            if anchor
                .birth()
                .is_none_or(|b| (b - child.birth).abs() > 1 || !in_window(b))
            {
                return None;
            }
            Some(Some(anchor.lstart.clone()))
        }
        None => leaderless_is_ours(
            rows,
            child.pgid,
            start,
            run_ended(dir, observed),
            crate::procs::boot_time(),
        )
        .then_some(None),
    }
}

/// True when a live member of the run's recorded agent group exists and the group is provably
/// this run's. A group that exists but is not attributable is somebody else's and does not
/// count as the run still being alive.
pub fn run_group_alive(dir: &Path, rows: &[Proc]) -> bool {
    let Some(child) = std::fs::read(dir.join("child"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Child>(&b).ok())
        .filter(|c| c.pid > 1 && c.pgid > 1)
    else {
        return false;
    };
    if !live(rows).any(|p| p.pgid == child.pgid) {
        return false;
    }
    run_start(dir).is_some_and(|start| attribute(rows, &child, start, dir, None).is_some())
}

/// `guard` is called before every signal; false aborts (the caller lost
/// ownership of the run).
pub fn stop_orphaned_run(dir: &Path, grace: Duration, guard: &dyn Fn() -> bool) -> Orphan {
    stop_orphaned_run_with(dir, grace, guard, false)
}

/// [`stop_orphaned_run`] when the caller knows the wrapper is gone for certain (its own reaper
/// collected it): a live process now at the wrapper's pid is then a reused pid whatever its
/// birth time says, and does not stop the scan (N16).
pub fn stop_orphaned_run_with(
    dir: &Path,
    grace: Duration,
    guard: &dyn Fn() -> bool,
    wrapper_reaped: bool,
) -> Orphan {
    stop_orphaned_run_seen(dir, grace, guard, wrapper_reaped, None)
}

/// [`stop_orphaned_run_with`] for a caller that saw the wrapper die: `observed_end` (unix
/// seconds, the reap or the moment contact was lost) is the upper bound for the births of the
/// members of a leaderless group. Without it the newest write of the wrapper's own files is.
pub fn stop_orphaned_run_seen(
    dir: &Path,
    grace: Duration,
    guard: &dyn Fn() -> bool,
    wrapper_reaped: bool,
    observed_end: Option<i64>,
) -> Orphan {
    let Some(wrapper) = crate::launch::read_pid(dir).filter(|&p| p > 1) else {
        return Orphan::Refused;
    };
    let child = std::fs::read(dir.join("child"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Child>(&b).ok())
        .filter(|c| c.pid > 1 && c.pgid > 1);
    let limit = match &child {
        Some(c) => Some(c.at + SLOP_S),
        None => run_start(dir).map(|t| t + SLOP_S),
    };
    let rows = if wrapper_reaped {
        table()
    } else {
        table_without_wrapper(&mut table, wrapper, dir, limit)
    };
    let Some(rows) = rows else {
        return Orphan::Refused;
    };
    let Some(child) = child else {
        return Orphan::Settled;
    };
    if !group_exists(child.pgid) || !live(&rows).any(|p| p.pgid == child.pgid) {
        return Orphan::Settled;
    }
    let Some(start) = run_start(dir) else {
        return Orphan::Refused;
    };
    let Some(anchor_birth) = attribute(&rows, &child, start, dir, observed_end) else {
        return Orphan::NotOurs;
    };
    let upper = anchor_birth
        .is_none()
        .then(|| run_ended(dir, observed_end).map(|e| e + SLOP_S))
        .flatten();
    for (sig, wait) in [
        (Signal::SIGTERM, grace.min(Duration::from_secs(25))),
        (Signal::SIGKILL, Duration::from_secs(1)),
    ] {
        // One signal per stage; then poll until the group is gone or the
        // stage's time is up (N15).
        let end = Instant::now() + wait;
        let mut sent = false;
        loop {
            let Some(rows) = table() else {
                return Orphan::Refused;
            };
            if !wrapper_reaped && wrapper_running(&rows, wrapper, dir, Some(child.at + SLOP_S)) {
                return Orphan::Refused;
            }
            let members: Vec<&Proc> = live(&rows).filter(|p| p.pgid == child.pgid).collect();
            if members.is_empty() {
                return Orphan::Settled;
            }
            // The group is still the one we attributed: its anchor, if alive,
            // is the same process, and no member predates the run.
            if members
                .iter()
                .any(|p| p.pid == child.pid && Some(&p.lstart) != anchor_birth.as_ref())
                || members
                    .iter()
                    .any(|p| p.birth().is_none_or(|b| b < start - SLOP_S))
                || upper.is_some_and(|u| members.iter().any(|p| p.birth().is_none_or(|b| b > u)))
            {
                return Orphan::NotOurs;
            }
            if !sent {
                if !guard() {
                    return Orphan::Refused;
                }
                let _ = killpg(Pid::from_raw(child.pgid), sig);
                sent = true;
            }
            if Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    match table() {
        Some(rows) if !live(&rows).any(|p| p.pgid == child.pgid) => Orphan::Settled,
        _ => Orphan::Refused,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::procs::birth_epoch;

    fn row(pid: i32, pgid: i32, lstart: &str) -> Proc {
        Proc {
            pid,
            ppid: 1,
            pgid,
            state: "S".into(),
            lstart: lstart.into(),
            command: "sleep".into(),
        }
    }

    const T0: &str = "Thu Dec 10 12:00:10 2026";

    fn at(lstart: &str) -> i64 {
        birth_epoch(lstart).unwrap()
    }

    /// What `ps` said about the wrapper (state, birth, command; `None`: nothing at all), one answer
    /// after the other; the last one stays. Returns the table that was accepted and the asks.
    fn seen(answers: &[Option<(&str, &str, &str)>]) -> (Option<Vec<Proc>>, usize) {
        let mut asked = 0;
        let mut table = || {
            let answer = answers[asked.min(answers.len() - 1)];
            asked += 1;
            let (state, lstart, command) = answer?;
            let wrapper = Proc {
                state: state.into(),
                command: command.into(),
                ..row(400, 400, lstart)
            };
            Some(vec![wrapper, row(900, 900, T0)])
        };
        let found = table_without_wrapper(&mut table, 400, Path::new("/r/1"), Some(at(T0) + 2));
        (found, asked)
    }

    #[test]
    fn a_wrapper_on_its_way_out_is_waited_for() {
        let running = Some(("S", T0, "/bin/pacer _attempt /r/1"));
        let leaving = Some(("S", T0, "(pacer)"));
        let gone = Some(("Z", T0, "<defunct>"));
        for name in ["(pacer)", "[pacer]"] {
            let (found, asked) = seen(&[Some(("S", T0, name)), Some(("S", T0, name)), gone]);
            assert_eq!(asked, 3);
            // The table is the one after it ended.
            assert!(found.unwrap()[0].is_dead());
        }
        // One that runs is refused at once, also when it only looked as if it was ending.
        assert_eq!(seen(&[running]), (None, 1));
        assert_eq!(seen(&[leaving, running]), (None, 2));
        // The run directory spelled another way: still the wrapper, by its birth.
        assert_eq!(
            seen(&[Some(("S", T0, "/bin/pacer _attempt /x/1"))]),
            (None, 1)
        );
        // Another process got the pid a second later: the wrapper is gone.
        let other = Some(("S", "Thu Dec 10 12:00:11 2026", "(sleep)"));
        assert!(seen(&[leaving, other]).0.is_some());
        // `ps` said nothing: asked again.
        assert!(seen(&[None, leaving, None, gone]).0.is_some());
    }

    #[test]
    fn what_never_ends_or_cannot_be_read_is_refused_after_the_wait() {
        for answer in [Some(("S", T0, "(pacer)")), None] {
            let started = Instant::now();
            assert_eq!(seen(&[answer]).0, None);
            assert!(started.elapsed() >= EXIT_WAIT);
        }
    }

    #[test]
    fn a_leaderless_group_born_inside_the_run_is_ours() {
        let start = at("Thu Dec 10 12:00:00 2026");
        let rows = [row(900, 500, T0)];
        assert!(leaderless_is_ours(
            &rows,
            500,
            start,
            Some(start + 60),
            Some(start - 3600)
        ));
    }

    #[test]
    fn a_reboot_since_the_run_started_refuses() {
        let start = at("Thu Dec 10 12:00:00 2026");
        // Everything now is newer than the run: births prove nothing.
        let rows = [row(900, 500, "Thu Dec 10 18:00:00 2026")];
        assert!(!leaderless_is_ours(
            &rows,
            500,
            start,
            Some(start + 60),
            Some(start + 3600)
        ));
        assert!(!leaderless_is_ours(
            &rows,
            500,
            start,
            Some(start + 60),
            None
        ));
    }

    #[test]
    fn a_member_born_after_the_wrapper_ended_refuses() {
        let start = at("Thu Dec 10 12:00:00 2026");
        let rows = [row(900, 500, "Thu Dec 10 12:10:00 2026")];
        assert!(!leaderless_is_ours(
            &rows,
            500,
            start,
            Some(start + 60),
            Some(start - 10)
        ));
        assert!(!leaderless_is_ours(
            &rows,
            500,
            start,
            None,
            Some(start - 10)
        ));
    }

    #[test]
    fn a_live_leader_or_an_older_member_refuses() {
        let start = at("Thu Dec 10 12:00:00 2026");
        let led = [row(500, 500, T0)];
        assert!(!leaderless_is_ours(
            &led,
            500,
            start,
            Some(start + 60),
            Some(start - 10)
        ));
        let old = [row(900, 500, "Thu Dec 10 11:00:00 2026")];
        assert!(!leaderless_is_ours(
            &old,
            500,
            start,
            Some(start + 60),
            Some(start - 10)
        ));
    }
}
