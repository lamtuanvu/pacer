//! Run one process with an argument vector, a deadline and bounded output (SEC-5).
//!
//! The child gets a scrubbed environment (no `PACER_*` variable), its own process group, and is
//! killed as a group when the deadline or the output bound is passed. No shell is involved.

use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Environment names a child may inherit. `ssh` needs the agent socket and the home; nothing
/// else (above all no `PACER_*` token) is passed on.
const INHERIT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
];

/// The inheritable part of the current environment.
pub fn scrubbed_env() -> Vec<(OsString, OsString)> {
    filter_env(std::env::vars_os())
}

/// Keep only the names in the allow list; `PACER_*` tokens and API keys never pass.
pub fn filter_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    vars.into_iter()
        .filter(|(k, _)| INHERIT.iter().any(|n| k == n))
        .collect()
}

pub enum StdinSource {
    None,
    Bytes(Vec<u8>),
    File(File),
}

pub struct Spec {
    pub argv: Vec<String>,
    pub env: Vec<(OsString, OsString)>,
    pub stdin: StdinSource,
    pub timeout: Duration,
    /// Bytes of stdout kept (or written to `stdout_file`); more kills the process.
    pub stdout_max: u64,
    /// Write stdout here instead of memory, hashing it on the way.
    pub stdout_file: Option<File>,
    pub cwd: Option<std::path::PathBuf>,
}

impl Spec {
    pub fn new(argv: Vec<String>, timeout: Duration, stdout_max: u64) -> Self {
        Self {
            argv,
            env: scrubbed_env(),
            stdin: StdinSource::None,
            timeout,
            stdout_max,
            stdout_file: None,
            cwd: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Output {
    /// `None` when a signal ended the process.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub overflow: bool,
    /// Bytes written to `stdout_file` and their SHA-256.
    pub staged_bytes: u64,
    pub staged_sha256: Option<String>,
}

#[derive(Default)]
struct Shared {
    buf: Mutex<Vec<u8>>,
    hasher: Mutex<Option<Sha256>>,
    bytes: AtomicU64,
    overflow: AtomicBool,
    done: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Read `from` into the shared buffer (or file). Past `max`: with `drain` the excess is read
/// and dropped so the writer never gets EPIPE; without it the reader stops and flags overflow.
fn pump(mut from: impl Read, max: u64, drain: bool, mut file: Option<File>, shared: Arc<Shared>) {
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let total = shared.bytes.fetch_add(n as u64, Ordering::SeqCst) + n as u64;
        if total > max {
            if drain {
                continue;
            }
            shared.overflow.store(true, Ordering::SeqCst);
            break;
        }
        match file.as_mut() {
            Some(f) => {
                if f.write_all(&chunk[..n]).is_err() {
                    shared.overflow.store(true, Ordering::SeqCst);
                    break;
                }
                if let Some(h) = lock(&shared.hasher).as_mut() {
                    h.update(&chunk[..n]);
                }
            }
            None => lock(&shared.buf).extend_from_slice(&chunk[..n]),
        }
    }
    if let Some(f) = file.as_mut() {
        let _ = f.flush();
    }
    shared.done.store(true, Ordering::SeqCst);
}

/// Kill the whole process group of `child`.
pub fn kill_group(child: &mut Child) {
    use nix::{
        sys::signal::{Signal, killpg},
        unistd::Pid,
    };
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    }
    let _ = child.kill();
}

/// Build the command for `argv` (program first), without starting it.
pub fn command(argv: &[String], env: &[(OsString, OsString)]) -> std::io::Result<Command> {
    let Some((program, rest)) = argv.split_first() else {
        return Err(std::io::Error::other("empty argument vector"));
    };
    let mut cmd = Command::new(program);
    cmd.args(rest).env_clear().envs(env.iter().cloned());
    cmd.process_group(0);
    Ok(cmd)
}

/// Run to completion, the deadline or the output bound, whichever comes first.
pub fn run(spec: Spec) -> std::io::Result<Output> {
    let mut cmd = command(&spec.argv, &spec.env)?;
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    let stdin_bytes = match spec.stdin {
        StdinSource::None => {
            cmd.stdin(Stdio::null());
            None
        }
        StdinSource::Bytes(bytes) => {
            cmd.stdin(Stdio::piped());
            Some(bytes)
        }
        StdinSource::File(file) => {
            cmd.stdin(Stdio::from(file));
            None
        }
    };
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let writer = child
        .stdin
        .take()
        .zip(stdin_bytes)
        .map(|(mut pipe, bytes)| {
            thread::spawn(move || {
                // A child that exits early closes the pipe; that is not an error here.
                let _ = pipe.write_all(&bytes);
            })
        });
    let out = Arc::new(Shared::default());
    let err = Arc::new(Shared::default());
    let staging = spec.stdout_file.is_some();
    if staging {
        *lock(&out.hasher) = Some(Sha256::new());
    }
    if let Some(stdout) = child.stdout.take() {
        let shared = out.clone();
        let (max, file) = (spec.stdout_max, spec.stdout_file);
        thread::spawn(move || pump(stdout, max, false, file, shared));
    } else {
        out.done.store(true, Ordering::SeqCst);
    }
    if let Some(stderr) = child.stderr.take() {
        let shared = err.clone();
        thread::spawn(move || pump(stderr, 64 * 1024, true, None, shared));
    } else {
        err.done.store(true, Ordering::SeqCst);
    }
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if out.overflow.load(Ordering::SeqCst) {
            kill_group(&mut child);
            break child.wait()?;
        }
        if started.elapsed() >= spec.timeout {
            timed_out = true;
            kill_group(&mut child);
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(5));
    };
    // Never join a thread that may block: wait for the writer up to a deadline, then let go.
    if let Some(w) = writer {
        let until = Instant::now() + Duration::from_secs(2);
        while !w.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        if w.is_finished() {
            let _ = w.join();
        }
    }
    // A background helper that inherited the pipes (a multiplexing master) must not hold us.
    let grace = Instant::now() + Duration::from_secs(2);
    while Instant::now() < grace
        && !(out.done.load(Ordering::SeqCst) && err.done.load(Ordering::SeqCst))
    {
        thread::sleep(Duration::from_millis(5));
    }
    let overflow = out.overflow.load(Ordering::SeqCst);
    let staged_sha256 = lock(&out.hasher)
        .take()
        .map(|h| h.finalize().iter().map(|b| format!("{b:02x}")).collect());
    let staged_bytes = if staging {
        out.bytes.load(Ordering::SeqCst)
    } else {
        0
    };
    let stdout = std::mem::take(&mut *lock(&out.buf));
    let stderr = std::mem::take(&mut *lock(&err.buf));
    Ok(Output {
        code: status.code(),
        signal: status.signal(),
        stdout,
        stderr,
        timed_out,
        overflow,
        staged_bytes,
        staged_sha256,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn sh(script: &str, timeout_ms: u64, max: u64) -> Output {
        let argv = vec!["/bin/sh".into(), "-c".into(), script.into()];
        run(Spec::new(argv, Duration::from_millis(timeout_ms), max)).unwrap()
    }

    #[test]
    fn captures_output_and_status() {
        let out = sh("printf hi; printf err >&2; exit 3", 5000, 1024);
        assert_eq!(
            (out.code, out.stdout, out.stderr),
            (Some(3), b"hi".to_vec(), b"err".to_vec())
        );
        assert!(!out.timed_out && !out.overflow);
    }

    #[test]
    fn a_deadline_kills_the_group() {
        let out = sh("sleep 30 & sleep 30", 200, 1024);
        assert!(out.timed_out);
        assert_eq!(out.signal, Some(9));
    }

    #[test]
    fn output_past_the_bound_kills() {
        let out = sh("yes | head -c 100000000", 10_000, 4096);
        assert!(out.overflow);
    }

    #[test]
    fn the_environment_is_scrubbed() {
        let argv = vec!["/usr/bin/env".into()];
        let mut spec = Spec::new(argv, Duration::from_secs(5), 65536);
        spec.env.push(("KEEP".into(), "1".into()));
        let out = run(spec).unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("KEEP=1") && !text.contains("PACER_"));
    }

    #[test]
    fn the_filter_drops_tokens_and_keys() {
        let vars = [
            ("PATH", "/bin"),
            ("PACER_TOKEN", "t"),
            ("PACER_HOME", "/h"),
            ("ANTHROPIC_API_KEY", "k"),
            ("OPENAI_API_KEY", "k"),
            ("HOME", "/h"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let kept = filter_env(vars);
        let names: Vec<_> = kept
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["PATH", "HOME"]);
    }

    #[test]
    fn a_noisy_stderr_does_not_break_the_child() {
        let out = sh("head -c 300000 /dev/zero >&2; printf done", 10_000, 1024);
        assert_eq!((out.code, out.stdout), (Some(0), b"done".to_vec()));
        assert_eq!(out.stderr.len(), 64 * 1024);
    }

    #[test]
    fn stdin_bytes_reach_the_child() {
        let mut spec = Spec::new(vec!["/bin/cat".into()], Duration::from_secs(5), 1024);
        spec.stdin = StdinSource::Bytes(b"abc".to_vec());
        assert_eq!(run(spec).unwrap().stdout, b"abc");
    }
}
