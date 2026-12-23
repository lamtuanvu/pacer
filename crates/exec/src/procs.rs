//! Process facts through `ps`, liveness, the reaper and group kill.
//!
//! `ps` is the only portable source of a process's state and birth time on
//! macOS without `unsafe` (libproc needs FFI). Birth time is `ps -o lstart=`
//! (whole seconds), checked as a window, never as an identity on its own.

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill, killpg};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    /// The `stat` column, for example `Ss` or `Z`.
    pub state: String,
    /// `ps -o lstart=`, for example `Thu Dec 10 12:00:00 2026`.
    pub lstart: String,
    pub command: String,
}

impl Proc {
    /// Z (zombie), E (exiting) and X (dead) are gone for our purposes (FIX15). macOS adds `E`
    /// after the run state (`?Es`, `SE+`); there an `X` after it means traced, not dead.
    pub fn is_dead(&self) -> bool {
        self.state.starts_with(['Z', 'X']) || self.state.contains('E')
    }

    pub fn birth(&self) -> Option<i64> {
        birth_epoch(&self.lstart)
    }
}

/// Unix seconds of a `ps` `lstart` value (local time).
pub fn birth_epoch(lstart: &str) -> Option<i64> {
    let parts: Vec<&str> = lstart.split_whitespace().collect();
    let text = parts.join(" ");
    let tm = jiff::fmt::strtime::parse("%a %b %e %H:%M:%S %Y", &text).ok()?;
    let civil = tm.to_datetime().ok()?;
    let zoned = civil.to_zoned(jiff::tz::TimeZone::system()).ok()?;
    Some(zoned.timestamp().as_second())
}

/// Unix seconds the machine booted: `kern.boottime` on macOS, `btime` in `/proc/stat` on Linux.
/// `None` when it cannot be read, which makes every boot-dependent rule refuse.
pub fn boot_time() -> Option<i64> {
    if let Ok(stat) = std::fs::read_to_string("/proc/stat") {
        return stat
            .lines()
            .find_map(|l| l.strip_prefix("btime "))
            .and_then(|v| v.trim().parse().ok());
    }
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.boottime"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let after = text.split("sec =").nth(1)?;
    after.trim_start().split(',').next()?.trim().parse().ok()
}

fn parse_row(line: &str) -> Option<Proc> {
    let mut it = line.split_whitespace();
    let pid = it.next()?.parse().ok()?;
    let ppid = it.next()?.parse().ok()?;
    let pgid = it.next()?.parse().ok()?;
    let state = it.next()?.to_string();
    let lstart: Vec<&str> = it.by_ref().take(5).collect();
    if lstart.len() != 5 {
        return None;
    }
    let command = it.collect::<Vec<_>>().join(" ");
    Some(Proc {
        pid,
        ppid,
        pgid,
        state,
        lstart: lstart.join(" "),
        command,
    })
}

fn ps(args: &[&str]) -> Option<Vec<Proc>> {
    let out = Command::new("ps")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    // `ps -p` exits 1 when the pid is gone; that is an empty answer, not an error.
    let text = String::from_utf8_lossy(&out.stdout);
    Some(text.lines().filter_map(parse_row).collect())
}

const COLUMNS: &str = "pid=,ppid=,pgid=,stat=,lstart=,command=";

/// The whole process table, or `None` when `ps` could not run or listed nothing (this process and
/// `ps` itself are always there): that is no proof that anything is gone.
pub fn table() -> Option<Vec<Proc>> {
    ps(&["-axww", "-o", COLUMNS]).filter(|rows| !rows.is_empty())
}

pub fn lookup(pid: i32) -> Option<Proc> {
    ps(&["-ww", "-o", COLUMNS, "-p", &pid.to_string()])?
        .into_iter()
        .find(|p| p.pid == pid)
}

/// `kill(pid, 0)` says the pid exists (EPERM counts: it exists).
pub fn pid_exists(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    matches!(kill(Pid::from_raw(pid), None), Ok(()) | Err(Errno::EPERM))
}

/// `kill(-pgid, 0)`: a live member exists (zombies count; callers check state).
pub fn group_exists(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    matches!(
        killpg(Pid::from_raw(pgid), None),
        Ok(()) | Err(Errno::EPERM)
    )
}

/// Signal the group, falling back to the direct child. Never signals pid
/// 0 or 1. Returns whether something was signalled.
pub fn kill_tree(pid: i32, sig: Signal) -> bool {
    if pid <= 1 {
        return false;
    }
    let p = Pid::from_raw(pid);
    killpg(p, sig).is_ok() || kill(p, sig).is_ok()
}

/// The command lines that identify an attempt's wrapper: ours, and the two
/// shapes the TypeScript runner used until cutover (`run.sh <dir>` and
/// `_session <dir>`).
pub fn is_wrapper_command(command: &str, dir: &Path) -> bool {
    let d = dir.display().to_string();
    let ours = format!("_attempt {d}");
    command.ends_with(&ours)
        || command.contains(&format!("{ours} "))
        || command.contains(&format!("{d}/run.sh"))
        || command.ends_with(&format!("_session {d}"))
}

/// A wrapper is alive when its pid exists, is not a zombie or exiting, and its
/// command line is this run's wrapper (a reused pid fails the last test).
pub fn wrapper_alive(pid: i32, dir: &Path) -> bool {
    if !pid_exists(pid) {
        return false;
    }
    lookup(pid).is_some_and(|p| !p.is_dead() && is_wrapper_command(&p.command, dir))
}

/// Liveness answers cached for 5 s per run directory.
#[derive(Default)]
pub struct LivenessCache {
    entries: Mutex<HashMap<String, (Instant, bool)>>,
}

const LIVENESS_TTL: Duration = Duration::from_secs(5);

impl LivenessCache {
    pub fn alive(&self, pid: i32, dir: &Path) -> bool {
        let key = format!("{pid}:{}", dir.display());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, alive)) = entries.get(&key)
            && at.elapsed() < LIVENESS_TTL
        {
            return *alive;
        }
        let alive = wrapper_alive(pid, dir);
        entries.insert(key, (Instant::now(), alive));
        alive
    }

    pub fn forget(&self, pid: i32, dir: &Path) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&format!("{pid}:{}", dir.display()));
    }
}

/// How a reaped process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Code(i32),
    Signal(i32),
}

impl Ended {
    /// The shell convention: 128 + signal.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Code(c) => c,
            Self::Signal(s) => 128 + s,
        }
    }
}

/// Collects the wrappers this process spawned. Earlier lives' wrappers are
/// reparented to init and are found by `wrapper_alive` instead.
#[derive(Default)]
pub struct Reaper {
    pids: Mutex<Vec<i32>>,
    ended: Mutex<HashMap<i32, Ended>>,
}

impl Reaper {
    pub fn register(&self, pid: i32) {
        self.pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
    }

    /// How `pid` ended, when this reaper collected it. A reaped wrapper is certainly gone, so
    /// the orphan scan need not guess from `ps` whether a process at its pid is the wrapper.
    pub fn ended(&self, pid: i32) -> Option<Ended> {
        self.ended
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .copied()
    }

    /// `waitpid(WNOHANG)` for every registered pid; returns those that ended.
    pub fn poll(&self) -> Vec<(i32, Ended)> {
        let ended = self.poll_inner();
        if !ended.is_empty() {
            let mut known = self.ended.lock().unwrap_or_else(|e| e.into_inner());
            // A pid is only reused after a wrap of the pid space; a bounded memory is enough.
            if known.len() > 4096 {
                known.clear();
            }
            known.extend(ended.iter().copied());
        }
        ended
    }

    fn poll_inner(&self) -> Vec<(i32, Ended)> {
        let mut pids = self.pids.lock().unwrap_or_else(|e| e.into_inner());
        let mut ended = Vec::new();
        pids.retain(
            |&pid| match waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::StillAlive) => true,
                Ok(WaitStatus::Exited(_, code)) => {
                    ended.push((pid, Ended::Code(code)));
                    false
                }
                Ok(WaitStatus::Signaled(_, sig, _)) => {
                    ended.push((pid, Ended::Signal(sig as i32)));
                    false
                }
                Err(Errno::EINTR) => true,
                // ECHILD: someone else reaped it, or it was never ours.
                _ => false,
            },
        );
        ended
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_ps_row() {
        let p = parse_row("123 1 123 Ss Thu Dec 10 12:00:00 2026 /usr/bin/pacer _attempt /r/1")
            .unwrap();
        assert_eq!((p.pid, p.ppid, p.pgid), (123, 1, 123));
        assert_eq!(p.lstart, "Thu Dec 10 12:00:00 2026");
        assert_eq!(p.command, "/usr/bin/pacer _attempt /r/1");
        assert!(!p.is_dead());
        assert!(birth_epoch(&p.lstart).is_some());
        for (state, dead) in [
            ("Z", true),
            ("X", true),
            ("E", true),
            ("?Es", true),
            ("SE+", true),
            ("SX+", false),
            ("R<sl+", false),
        ] {
            let p = Proc {
                state: state.into(),
                ..p.clone()
            };
            assert_eq!(p.is_dead(), dead, "{state}");
        }
        // Single-digit days come space padded in `ps` output.
        let padded = parse_row("1 1 1 S Thu Dec  3 09:05:07 2026 x").unwrap();
        assert!(padded.birth().is_some(), "{}", padded.lstart);
    }

    #[test]
    fn zombie_and_exiting_are_dead() {
        for state in ["Z", "Z+", "E", "X"] {
            let p = Proc {
                pid: 1,
                ppid: 1,
                pgid: 1,
                state: state.into(),
                lstart: String::new(),
                command: String::new(),
            };
            assert!(p.is_dead(), "{state}");
        }
    }

    #[test]
    fn our_own_process_is_listed_with_a_plausible_birth() {
        let me = lookup(std::process::id() as i32).unwrap();
        let birth = me.birth().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!(
            birth <= now + 1 && now - birth < 86_400 * 30,
            "{birth} {now}"
        );
    }

    #[test]
    fn wrapper_command_shapes() {
        let d = Path::new("/runs/t/1");
        assert!(is_wrapper_command("/x/pacer _attempt /runs/t/1", d));
        assert!(is_wrapper_command(
            "/bin/sh /runs/t/1/run.sh /runs/t/1 claude",
            d
        ));
        assert!(is_wrapper_command("/x/pacer _session /runs/t/1", d));
        assert!(!is_wrapper_command("/x/pacer _attempt /runs/t/10", d));
        assert!(!is_wrapper_command("/usr/bin/vim", d));
    }
}
