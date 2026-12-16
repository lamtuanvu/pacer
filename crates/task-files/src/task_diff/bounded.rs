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
/// TypeScript's `markPathUnreachable`. It stops a hung mount from pinning one thread per call.
const UNREACHABLE_FOR: Duration = Duration::from_secs(30);
/// Wait for the output pipes after the child exits; a grandchild that kept one open is left.
const PIPE_GRACE: Duration = Duration::from_millis(200);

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

fn unreachable_paths() -> &'static Mutex<HashMap<String, Instant>> {
    static PATHS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    PATHS.get_or_init(Mutex::default)
}

pub(crate) fn probe_dir(path: &str, timeout: Duration) -> Probe {
    probe_with(path, timeout, |p| {
        std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false)
    })
}

pub(crate) fn probe_with(
    path: &str,
    timeout: Duration,
    stat: impl FnOnce(String) -> bool + Send + 'static,
) -> Probe {
    if path.is_empty() {
        return Probe::Missing;
    }
    if let Ok(mut paths) = unreachable_paths().lock() {
        match paths.get(path) {
            Some(at) if at.elapsed() < UNREACHABLE_FOR => return Probe::Unreachable,
            Some(_) => {
                paths.remove(path);
            }
            None => {}
        }
    }
    let owned = path.to_owned();
    match bounded(timeout, move || stat(owned)) {
        Some(true) => Probe::Dir,
        Some(false) => Probe::Missing,
        None => {
            if let Ok(mut paths) = unreachable_paths().lock() {
                paths.insert(path.to_owned(), Instant::now());
            }
            Probe::Unreachable
        }
    }
}

#[cfg(test)]
pub(crate) fn forget_unreachable(path: &str) {
    if let Ok(mut paths) = unreachable_paths().lock() {
        paths.remove(path);
    }
}

fn kill_group_and_reap(mut child: std::process::Child) {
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
    let _ = std::thread::Builder::new()
        .name("pacer-git-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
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

/// Runs `program` in its own process group and kills the group once `timeout_ms` passes.
pub(crate) fn run_bounded(
    program: &str,
    args: &[String],
    timeout_ms: u64,
) -> Result<GitRunResult, TaskDiffError> {
    use std::process::{Command, Stdio};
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
                kill_group_and_reap(child);
                return Err(error.into());
            }
        }
        if Instant::now() >= deadline {
            kill_group_and_reap(child);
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
        let result = run_bounded("sh", &args, 150);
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
        let result = run_bounded("sh", &args, 5_000).unwrap();
        assert_eq!((result.code, result.stdout.trim()), (0, "out"));
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
    }
}
