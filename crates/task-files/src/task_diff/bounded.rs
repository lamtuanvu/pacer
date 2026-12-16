//! Bounded external reads: a child that is killed by process group at its deadline and reaped
//! off the caller's thread, and a filesystem probe that cannot pin the caller. TypeScript's
//! `boundedGitRead` and `withTimeout` resolve on a timer and never wait for what they started;
//! so do these.
use super::{GitRunResult, TaskDiffError};
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// How long a path that did not answer is answered "unreachable" without asking again, as
/// TypeScript's `markPathUnreachable`. It stops a hung mount from costing a thread or a process
/// per call.
const UNREACHABLE_FOR: Duration = Duration::from_secs(30);
/// Most remembered paths; the oldest goes first.
const MEMO_CAP: usize = 256;
/// A git read with a bound below this is a short (summary) read. Only a read at or above it
/// speaks for the whole path; a short read that misses its bound marks the short-read memo only,
/// so a 250 ms `task.get` miss cannot make a 10 s `task.diff` answer "unreachable".
pub(crate) const FULL_READ_BOUND_MS: u64 = 10_000;
/// Wait for the output pipes after the child exits; a grandchild that kept one open is left.
const PIPE_GRACE: Duration = Duration::from_millis(200);

/// What the service remembers about paths that stopped answering.
#[derive(Default)]
struct Memo {
    /// Paths that missed a bound, with when.
    unreachable: HashMap<String, Instant>,
    /// Paths with a stat that missed its bound and has not ended (stuck in the kernel), counted.
    stat_stuck: HashMap<String, usize>,
    /// Paths with a killed git not yet reaped (it may be stuck in the kernel), counted.
    git_unreaped: HashMap<String, usize>,
    /// Paths where a short read missed its bound, with when. Only short reads consult it.
    slow: HashMap<String, Instant>,
    /// Paths with a killed short-read git not yet reaped, counted. Only short reads consult it.
    short_unreaped: HashMap<String, usize>,
}

impl Memo {
    fn sweep(&mut self) {
        self.unreachable
            .retain(|_, at| at.elapsed() < UNREACHABLE_FOR);
        self.slow.retain(|_, at| at.elapsed() < UNREACHABLE_FOR);
    }

    /// `blocked`, and also a short-read miss: what a short read must not start on.
    fn blocked_short(&mut self, path: &str) -> bool {
        self.blocked(path) || self.slow.contains_key(path) || self.short_unreaped.contains_key(path)
    }

    fn mark_slow(&mut self, path: &str) {
        self.sweep();
        if self.slow.len() >= MEMO_CAP
            && let Some(oldest) = self
                .slow
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(path, _)| path.clone())
        {
            self.slow.remove(&oldest);
        }
        self.slow.insert(path.to_owned(), Instant::now());
    }

    /// Nothing may start on `path`: it missed a bound lately, or something stuck is still there.
    fn blocked(&mut self, path: &str) -> bool {
        self.sweep();
        self.unreachable.contains_key(path)
            || self.stat_stuck.contains_key(path)
            || self.git_unreaped.contains_key(path)
    }

    fn mark(&mut self, path: &str) {
        self.sweep();
        if self.unreachable.len() >= MEMO_CAP
            && let Some(oldest) = self
                .unreachable
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(path, _)| path.clone())
        {
            self.unreachable.remove(&oldest);
        }
        self.unreachable.insert(path.to_owned(), Instant::now());
    }
}

fn memo() -> std::sync::MutexGuard<'static, Memo> {
    static MEMO: OnceLock<Mutex<Memo>> = OnceLock::new();
    MEMO.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The path after `-C` in a git argv: what its read depends on.
pub(crate) fn git_path(argv: &[String]) -> Option<&str> {
    let at = argv.iter().position(|a| a == "-C")?;
    argv.get(at + 1).map(String::as_str)
}

/// True when a short read may not start on `path`: as `path_blocked`, or a short read missed its
/// bound lately.
pub(crate) fn path_blocked_short(path: &str) -> bool {
    memo().blocked_short(path)
}

/// Remembers that a short read of `path` missed its bound. Full reads and stats are not affected.
pub(crate) fn mark_slow(path: &str) {
    memo().mark_slow(path);
}

/// Remembers `path` as unreachable, as TypeScript's `markPathUnreachable`.
#[cfg(test)]
pub(crate) fn mark_unreachable(path: &str) {
    memo().mark(path);
}

/// Runs `f` on a helper thread and waits at most `timeout`. `None` when it did not finish; the
/// helper is left to finish (or hang) by itself.
pub(crate) fn bounded<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (send, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name("pacer-bounded-probe".into())
        .spawn(move || {
            let _ = send.send(f());
        })
        .ok()?;
    receive.recv_timeout(timeout).ok()
}

/// What a bounded look at a worktree path found.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Probe {
    Dir,
    Missing,
    /// The path did not answer in time, now or within the last 30 seconds.
    Unreachable,
}

pub(crate) fn probe_dir(path: &str, timeout: Duration) -> Probe {
    probe_with(path, timeout, |p| {
        std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false)
    })
}

/// Lowers the count of `path` in `counts`, dropping the entry at zero.
fn release(counts: &mut HashMap<String, usize>, path: &str) {
    if let Some(n) = counts.get_mut(path) {
        *n -= 1;
        if *n == 0 {
            counts.remove(path);
        }
    }
}

/// How one stat ended or stalled. Both flags change only under the memo lock, so a stat that
/// ends just as its probe gives up is counted as stuck exactly when it has not ended.
#[derive(Default)]
struct StatState {
    ended: bool,
    counted: bool,
}

/// Marks a stat as ended, however it ends, and frees its stuck count if it had one.
struct StatGuard(String, Arc<Mutex<StatState>>);

impl Drop for StatGuard {
    fn drop(&mut self) {
        let mut memo = memo();
        let mut state = self
            .1
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ended = true;
        if state.counted {
            release(&mut memo.stat_stuck, &self.0);
        }
    }
}

pub(crate) fn probe_with(
    path: &str,
    timeout: Duration,
    stat: impl FnOnce(String) -> bool + Send + 'static,
) -> Probe {
    if path.is_empty() {
        return Probe::Missing;
    }
    {
        let mut memo = memo();
        // A stat that missed its bound and has not ended is the answer: a hung mount gets one
        // stuck thread, not one per 30 s.
        if memo.blocked(path) {
            return Probe::Unreachable;
        }
    }
    let owned = path.to_owned();
    let state = Arc::new(Mutex::new(StatState::default()));
    let guard = StatGuard(path.to_owned(), Arc::clone(&state));
    match bounded(timeout, move || {
        let _guard = guard;
        stat(owned)
    }) {
        Some(true) => Probe::Dir,
        Some(false) => Probe::Missing,
        None => {
            let mut memo = memo();
            memo.mark(path);
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.ended {
                state.counted = true;
                *memo.stat_stuck.entry(path.to_owned()).or_default() += 1;
            }
            Probe::Unreachable
        }
    }
}

#[cfg(test)]
pub(crate) fn forget_unreachable(path: &str) {
    let mut memo = memo();
    memo.unreachable.remove(path);
    memo.stat_stuck.remove(path);
    memo.git_unreaped.remove(path);
    memo.slow.remove(path);
    memo.short_unreaped.remove(path);
}

fn kill_group_and_reap(child: std::process::Child, key: Option<UnreapedKey>) {
    kill_group_and_reap_with(child, key, |job| {
        std::thread::Builder::new()
            .name("pacer-git-reaper".into())
            .spawn(job)
            .map(|_| ())
    });
}

/// `spawn` starts the reaper; when it cannot, the path's unreaped mark is released at once,
/// because nothing would ever clear it, and the child gets one non-blocking reap.
fn kill_group_and_reap_with(
    mut child: std::process::Child,
    key: Option<UnreapedKey>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;
        if let Ok(pid) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
    let _ = child.kill();
    // A process stuck in the kernel cannot be reaped yet; the caller must not wait for it.
    let release_key = key.clone();
    let reaper = move || {
        let _ = child.wait();
        if let Some(key) = key {
            release_unreaped(&key);
        }
    };
    // The job is moved into `spawn`; keep the child reachable for the failure path.
    let shared = Arc::new(Mutex::new(Some(reaper)));
    let job = Arc::clone(&shared);
    let spawned = spawn(Box::new(move || {
        if let Some(run) = job.lock().ok().and_then(|mut slot| slot.take()) {
            run();
        }
    }));
    if spawned.is_err() {
        if let Some(key) = release_key {
            release_unreaped(&key);
        }
        // Dropping the unrun job drops the child without waiting; the group is already killed.
        drop(shared);
    }
}

type Buffer = Arc<Mutex<Vec<u8>>>;

fn drain(pipe: Option<impl Read + Send + 'static>) -> (Buffer, mpsc::Receiver<()>) {
    let buffer = Buffer::default();
    let (done, finished) = mpsc::channel();
    let sink = Arc::clone(&buffer);
    std::thread::spawn(move || {
        if let Some(mut pipe) = pipe {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut bytes) = sink.lock() {
                    bytes.extend_from_slice(&chunk[..n]);
                }
            }
        }
        let _ = done.send(());
    });
    (buffer, finished)
}

fn text(buffer: &Buffer) -> String {
    buffer
        .lock()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// A killed git not yet reaped: its path and the class of its read.
#[derive(Clone)]
struct UnreapedKey {
    path: String,
    short: bool,
}

fn release_unreaped(key: &UnreapedKey) {
    let mut memo = memo();
    let counts = if key.short {
        &mut memo.short_unreaped
    } else {
        &mut memo.git_unreaped
    };
    release(counts, &key.path);
}

/// Records a git killed on `path` as not yet reaped. A full read also marks the path unreachable;
/// a short read marks the short-read memo only.
fn unreaped(path: &str, timeout_ms: u64) -> UnreapedKey {
    let short = timeout_ms < FULL_READ_BOUND_MS;
    let mut memo = memo();
    if short {
        memo.mark_slow(path);
        *memo.short_unreaped.entry(path.to_owned()).or_default() += 1;
    } else {
        memo.mark(path);
        *memo.git_unreaped.entry(path.to_owned()).or_default() += 1;
    }
    UnreapedKey {
        path: path.to_owned(),
        short,
    }
}

/// Runs `program` in its own process group and kills the group once `timeout_ms` passes.
pub(crate) fn run_bounded(
    program: &str,
    args: &[String],
    timeout_ms: u64,
    path: Option<&str>,
) -> Result<GitRunResult, TaskDiffError> {
    use std::process::{Command, Stdio};
    // A path that missed a bound, or still holds a stuck stat or git, starts nothing new.
    if let Some(path) = path
        && (if timeout_ms < FULL_READ_BOUND_MS {
            memo().blocked_short(path)
        } else {
            memo().blocked(path)
        })
    {
        return Err(TaskDiffError::Git(
            "cannot read: path is unreachable".into(),
        ));
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    let (out, out_done) = drain(child.stdout.take());
    let (err, err_done) = drain(child.stderr.take());
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut pause = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let key = path.map(|p| unreaped(p, timeout_ms));
                kill_group_and_reap(child, key);
                return Err(error.into());
            }
        }
        if Instant::now() >= deadline {
            let key = path.map(|p| unreaped(p, timeout_ms));
            kill_group_and_reap(child, key);
            return Err(TaskDiffError::Git("git read timed out".into()));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(15));
    };
    let grace = Instant::now() + PIPE_GRACE;
    for done in [&out_done, &err_done] {
        let _ = done.recv_timeout(grace.saturating_duration_since(Instant::now()));
    }
    Ok(GitRunResult {
        code: status.code().unwrap_or(-1),
        stdout: text(&out),
        stderr: text(&err),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_failed_reaper_spawn_releases_the_unreaped_mark() {
        let path = "/nonexistent/reaper-spawn-failure";
        forget_unreachable(path);
        let child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let key = unreaped(path, FULL_READ_BOUND_MS);
        assert!(memo().blocked(path));
        kill_group_and_reap_with(child, Some(key), |_| {
            Err(std::io::Error::other("no threads"))
        });
        assert!(!memo().git_unreaped.contains_key(path));
        forget_unreachable(path);
    }

    #[test]
    fn a_short_read_miss_blocks_short_reads_only() {
        let path = "/pacer-test/short-miss";
        forget_unreachable(path);
        let args = ["-c".to_owned(), "sleep 30".to_owned()];
        let first = run_bounded("sh", &args, 100, Some(path));
        assert!(matches!(first, Err(TaskDiffError::Git(m)) if m.contains("timed out")));
        assert!(memo().blocked_short(path));
        // The shared memo is untouched, even before the killed child is reaped.
        assert!(!memo().blocked(path));
        let again = run_bounded("sh", &args, 100, Some(path));
        assert!(matches!(again, Err(TaskDiffError::Git(m)) if m.contains("unreachable")));
        // A full-bound read still starts.
        let full = run_bounded("echo", &["ok".to_owned()], FULL_READ_BOUND_MS, Some(path));
        assert_eq!(full.unwrap().stdout.trim(), "ok");
        forget_unreachable(path);
    }

    #[test]
    fn a_probe_that_never_returns_is_unreachable_and_remembered() {
        let path = "/pacer-test/hung-mount";
        forget_unreachable(path);
        let start = Instant::now();
        let first = probe_with(path, Duration::from_millis(100), |_| {
            std::thread::sleep(Duration::from_secs(30));
            true
        });
        assert_eq!(first, Probe::Unreachable);
        assert!(start.elapsed() < Duration::from_secs(5));
        // Remembered: the second call does not start another stat.
        let again = Instant::now();
        let second = probe_with(path, Duration::from_secs(10), |_| true);
        assert_eq!(second, Probe::Unreachable);
        assert!(again.elapsed() < Duration::from_millis(50));
        forget_unreachable(path);
    }

    #[test]
    fn a_child_that_ignores_term_and_holds_its_pipes_is_killed_by_group_without_waiting() {
        // The shell ignores TERM and starts a grandchild that inherits the pipes.
        let args = [
            "-c".to_owned(),
            "trap '' TERM; sleep 30 & sleep 30".to_owned(),
        ];
        let start = Instant::now();
        let result = run_bounded("sh", &args, 150, None);
        assert!(matches!(result, Err(TaskDiffError::Git(m)) if m.contains("timed out")));
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn a_surviving_grandchild_cannot_block_the_output_of_a_finished_child() {
        let args = ["-c".to_owned(), "echo out; sleep 30 & exit 0".to_owned()];
        let start = Instant::now();
        let result = run_bounded("sh", &args, 5_000, None).unwrap();
        assert_eq!((result.code, result.stdout.trim()), (0, "out"));
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn a_path_that_timed_out_starts_no_more_children() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("spawns");
        let path = "/pacer-test/hung-git-path";
        forget_unreachable(path);
        let args = [
            "-c".to_owned(),
            format!("echo x >> '{}'; sleep 30", counter.display()),
        ];
        let first = run_bounded("sh", &args, 150, Some(path));
        assert!(matches!(first, Err(TaskDiffError::Git(m)) if m.contains("timed out")));
        // Twenty more calls, as twenty `task.get` re-reads, spawn nothing.
        for _ in 0..20 {
            let again = Instant::now();
            let refused = run_bounded("sh", &args, 150, Some(path));
            assert!(matches!(refused, Err(TaskDiffError::Git(m)) if m.contains("unreachable")));
            assert!(again.elapsed() < Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1
        );
        forget_unreachable(path);
    }

    #[test]
    fn a_stat_that_is_still_stuck_is_not_started_again_after_the_memo_expires() {
        let path = "/pacer-test/stuck-stat";
        forget_unreachable(path);
        let started = Arc::new(Mutex::new(0u32));
        let probe = |started: Arc<Mutex<u32>>| {
            probe_with(path, Duration::from_millis(50), move |_| {
                *started.lock().unwrap() += 1;
                std::thread::sleep(Duration::from_millis(600));
                true
            })
        };
        assert_eq!(probe(Arc::clone(&started)), Probe::Unreachable);
        for _ in 0..3 {
            // The 30 s memo has run out, but the first stat has not ended.
            memo().unreachable.remove(path);
            assert_eq!(probe(Arc::clone(&started)), Probe::Unreachable);
        }
        assert_eq!(*started.lock().unwrap(), 1);
        std::thread::sleep(Duration::from_millis(900));
        memo().unreachable.remove(path);
        assert_eq!(
            probe_with(path, Duration::from_millis(500), |_| true),
            Probe::Dir
        );
        assert!(!memo().stat_stuck.contains_key(path));
        forget_unreachable(path);
    }

    #[test]
    fn concurrent_probes_of_a_healthy_path_do_not_block_each_other() {
        let path = "/pacer-test/healthy-stat";
        forget_unreachable(path);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    probe_with(path, Duration::from_secs(2), |_| {
                        std::thread::sleep(Duration::from_millis(100));
                        true
                    })
                })
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), Probe::Dir);
        }
        forget_unreachable(path);
    }

    #[test]
    fn the_memo_is_capped_and_sweeps_expired_entries() {
        for n in 0..(MEMO_CAP + 40) {
            memo().mark(&format!("/pacer-test/cap/{n}"));
        }
        assert!(memo().unreachable.len() <= MEMO_CAP);
        memo()
            .unreachable
            .retain(|p, _| !p.starts_with("/pacer-test/cap/"));
    }

    #[test]
    fn the_git_path_is_the_one_after_dash_c() {
        let argv: Vec<String> = ["git", "--literal-pathspecs", "-C", "/w", "diff"]
            .map(str::to_owned)
            .into();
        assert_eq!(git_path(&argv), Some("/w"));
        assert_eq!(git_path(&argv[..2]), None);
    }
}
