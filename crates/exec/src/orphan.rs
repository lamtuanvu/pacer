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
    /// Cannot attribute the group to this run, or the wrapper is alive: no
    /// signal was sent.
    Refused,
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

fn live(rows: &[Proc]) -> impl Iterator<Item = &Proc> {
    rows.iter().filter(|p| !p.is_dead())
}

/// `guard` is called before every signal; false aborts (the caller lost
/// ownership of the run).
pub fn stop_orphaned_run(dir: &Path, grace: Duration, guard: &dyn Fn() -> bool) -> Orphan {
    let Some(wrapper) = crate::launch::read_pid(dir).filter(|&p| p > 1) else {
        return Orphan::Refused;
    };
    let Some(rows) = table() else {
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
    if wrapper_running(&rows, wrapper, dir, limit) {
        return Orphan::Refused;
    }
    let Some(child) = child else {
        return Orphan::Settled;
    };
    if !group_exists(child.pgid) || !live(&rows).any(|p| p.pgid == child.pgid) {
        return Orphan::Settled;
    }
    let Some(start) = run_start(dir) else {
        return Orphan::Refused;
    };
    let in_window = |birth: i64| birth >= start - SLOP_S && birth <= child.at + SLOP_S;
    // The recorded child anchors the group to this run.
    let Some(anchor) = live(&rows).find(|p| p.pid == child.pid && p.pgid == child.pgid) else {
        return Orphan::Refused;
    };
    // Same birth as recorded, and inside the run's window: a pid reused by
    // another process fails one or the other.
    if anchor
        .birth()
        .is_none_or(|b| (b - child.birth).abs() > 1 || !in_window(b))
    {
        return Orphan::Refused;
    }
    let anchor_birth = anchor.lstart.clone();
    // TODO(S1.10, N14): when the anchor is gone but members remain, accept
    // the group if no live member has pid == pgid and every member was born
    // inside [start - 2 s, now]. Until then such a group is `Refused` (this
    // matches the TypeScript scan).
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
            if wrapper_running(&rows, wrapper, dir, Some(child.at + SLOP_S)) {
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
                .any(|p| p.pid == child.pid && p.lstart != anchor_birth)
                || members
                    .iter()
                    .any(|p| p.birth().is_none_or(|b| b < start - SLOP_S))
            {
                return Orphan::Refused;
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
