//! One bounded provider command for the usage readers (SEC-5): an argument vector, a minimal
//! environment, a fixed timeout, bounded output, and a whole process group that dies with the
//! call. Port of `run` in `src/plugins/capability-spawn.ts`, without the plugin transport.

use crate::login_path::on_path;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use pacer_foundation::Ctx;
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Output cap per stream (`MAX_OUTPUT`).
pub const MAX_OUTPUT: usize = 1_048_576;
const GRACE: Duration = Duration::from_millis(100);
/// How long output may stay open after the leader is gone (the host waited 100 ms; a starved
/// reader thread on a loaded host needs more).
const POST_EXIT: Duration = Duration::from_millis(250);
/// Reader threads alive across the service, including those left behind by a descendant that
/// kept a pipe. Above the cap a new run is refused.
const MAX_LIVE_READERS: usize = 128;
/// The service-wide count of live reader threads.
fn global_readers() -> Arc<AtomicUsize> {
    static LIVE: std::sync::OnceLock<Arc<AtomicUsize>> = std::sync::OnceLock::new();
    LIVE.get_or_init(|| Arc::new(AtomicUsize::new(0))).clone()
}

struct ReaderSlot(Arc<AtomicUsize>);
impl ReaderSlot {
    fn take(live: &Arc<AtomicUsize>) -> Self {
        live.fetch_add(1, Ordering::SeqCst);
        Self(live.clone())
    }
}
impl Drop for ReaderSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The environment variables every provider command may see.
const BASE_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];
const ARK_ENV: &[&str] = &[
    "ARK_API_KEY",
    "ARK_BASE_URL",
    "ARK_PROFILE",
    "ARK_PROJECT_NAME",
    "ARK_REGION",
];
const IDENTITY_ENV: &[&str] = &["USER", "LOGNAME"];

/// `minimalEnvironment`: the base set plus what one executable needs.
pub fn minimal_environment(
    env: &HashMap<String, String>,
    executable: &str,
) -> HashMap<String, String> {
    let extra: Vec<&str> = match executable {
        "arkcli" => crate::usage_spec::NETWORK_ENV
            .iter()
            .chain(ARK_ENV)
            .copied()
            .collect(),
        "opencode" | "claude" | "codex" => IDENTITY_ENV
            .iter()
            .chain(crate::usage_spec::NETWORK_ENV)
            .copied()
            .collect(),
        _ => Vec::new(),
    };
    BASE_ENV
        .iter()
        .copied()
        .chain(extra)
        .filter_map(|key| env.get(key).map(|v| (key.to_string(), v.clone())))
        .collect()
}

#[derive(Debug, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// A stream passed its cap; the child was stopped.
    pub too_large: bool,
    /// A descendant kept an output pipe open past the leader's exit: cleanup is unverified.
    pub retained: bool,
    /// Refused before spawning: too many reader threads are still held by earlier helpers.
    pub refused: bool,
}

/// A run refused because earlier helpers still hold reader threads.
pub const READER_LIMIT: &str =
    "provider reader limit reached; earlier helpers still hold output pipes";

/// What the plugin host said when a descendant retained the pipes.
pub const RETAINED: &str = "provider descendant retained output pipes; cleanup unverified";

/// What to write to the child, and when it counts as answered.
pub struct Exchange {
    pub request: &'static str,
    /// Called on each complete stdout line; `true` closes stdin (the answer is in).
    pub answered: fn(&str) -> bool,
    /// Cap on stdout for this exchange.
    pub stdout_cap: usize,
}

pub struct Call<'a> {
    pub argv: &'a [&'a str],
    pub env: HashMap<String, String>,
    pub timeout: Duration,
    pub exchange: Option<Exchange>,
}

fn signal_group(pgid: i32, signal: Signal) {
    let _ = killpg(Pid::from_raw(pgid), signal);
}

/// Reads one stream into `sink` up to `cap` bytes; flags `big` at the cap.
fn drain(
    mut stream: impl Read,
    cap: usize,
    big: Arc<AtomicBool>,
    sink: Arc<Mutex<Vec<u8>>>,
    mut on_line: impl FnMut(&str),
) {
    let mut seen = 0usize;
    let mut pending = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if seen + n > cap {
                    big.store(true, Ordering::SeqCst);
                    break;
                }
                seen += n;
                if let Ok(mut all) = sink.lock() {
                    all.extend_from_slice(&chunk[..n]);
                }
                pending.extend_from_slice(&chunk[..n]);
                while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=end).collect();
                    on_line(String::from_utf8_lossy(&line[..line.len() - 1]).as_ref());
                }
                if pending.len() > 64_000 {
                    pending.drain(..pending.len() - 64_000);
                }
            }
        }
    }
}

/// Runs the command; `None` when its executable is not on `PATH` (the caller reports the
/// `not found` text the plugin host gave: exit 127).
pub fn run(ctx: &Ctx, command: Call<'_>) -> Option<Output> {
    run_counted(ctx, command, &global_readers(), MAX_LIVE_READERS)
}

fn run_counted(
    ctx: &Ctx,
    command: Call<'_>,
    live: &Arc<AtomicUsize>,
    max_live: usize,
) -> Option<Output> {
    let name = command.argv.first()?;
    let search = ctx.env.get("PATH").map(String::as_str).unwrap_or_default();
    let path = on_path(search, name)?;
    let exchange = command.exchange;
    if live.load(Ordering::SeqCst) + 2 > max_live {
        return Some(Output {
            code: 1,
            refused: true,
            ..Output::default()
        });
    }
    let mut child = match Command::new(&path)
        .args(&command.argv[1..])
        .env_clear()
        .envs(&command.env)
        .stdin(if exchange.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return None,
    };
    let pgid = child.id() as i32;
    let big = Arc::new(AtomicBool::new(false));
    let answered = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut stdin = child.stdin.take();
    if let (Some(pipe), Some(exchange)) = (stdin.as_mut(), exchange.as_ref()) {
        // A closed pipe is the child's own business; its exit says why.
        let _ = pipe.write_all(exchange.request.as_bytes());
    }
    let cap_out = exchange.as_ref().map_or(MAX_OUTPUT, |e| e.stdout_cap);
    let answered_fn = exchange.as_ref().map(|e| e.answered);
    let out_sink = Arc::new(Mutex::new(Vec::new()));
    let err_sink = Arc::new(Mutex::new(Vec::new()));
    let mut streams = 0;
    // Reader threads are never joined: a descendant outside the group can keep a pipe open
    // for as long as it likes, and then the thread is left to end with it.
    if let Some(stream) = child.stdout.take() {
        streams += 1;
        let (big, answered, done, sink) = (
            big.clone(),
            answered.clone(),
            done_tx.clone(),
            out_sink.clone(),
        );
        let slot = ReaderSlot::take(live);
        std::thread::spawn(move || {
            let _slot = slot;
            drain(stream, cap_out, big, sink, |line| {
                if let Some(check) = answered_fn
                    && check(line)
                {
                    answered.store(true, Ordering::SeqCst);
                }
            });
            let _ = done.send(());
        });
    }
    if let Some(stream) = child.stderr.take() {
        streams += 1;
        let (big, done, sink) = (big.clone(), done_tx.clone(), err_sink.clone());
        let slot = ReaderSlot::take(live);
        std::thread::spawn(move || {
            let _slot = slot;
            drain(stream, MAX_OUTPUT, big, sink, |_| {});
            let _ = done.send(());
        });
    }
    drop(done_tx);

    let start = Instant::now();
    let mut timed_out = false;
    let mut status = None;
    loop {
        if answered.load(Ordering::SeqCst) {
            stdin = None;
        }
        match child.try_wait() {
            Ok(Some(done)) => {
                status = Some(done);
                break;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if start.elapsed() >= command.timeout || big.load(Ordering::SeqCst) {
            timed_out = !big.load(Ordering::SeqCst);
            // Stop the whole group. The leader stays unreaped until the group has been killed
            // for good, even when it dies on the TERM, so the group number stays reserved
            // (a zombie leader keeps it) and descendants that ignore TERM still get the KILL.
            signal_group(pgid, Signal::SIGTERM);
            std::thread::sleep(GRACE);
            signal_group(pgid, Signal::SIGKILL);
            status = child.wait().ok();
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(stdin);
    // The leader is reaped, so its group is never signalled again (its number could be reused).
    // Output still open after a short wait is held by a descendant outside the group (as in
    // the TypeScript host: 100 ms, then the streams are abandoned and cleanup is unverified).
    let deadline = Instant::now() + POST_EXIT;
    let retained = (0..streams).any(|_| {
        done_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_err()
    });
    let take = |sink: &Arc<Mutex<Vec<u8>>>| {
        sink.lock()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let (stdout, stderr) = (take(&out_sink), take(&err_sink));
    Some(Output {
        code: status.and_then(|s| s.code()).unwrap_or(1),
        stdout,
        stderr,
        timed_out,
        too_large: big.load(Ordering::SeqCst),
        retained,
        refused: false,
    })
}

#[cfg(test)]
pub(crate) mod testkit {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::fs::PermissionsExt;

    /// A shell stub named `name` in `dir`.
    pub(crate) fn stub(dir: &std::path::Path, name: &str, body: &str) {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(test)]
#[path = "provider_proc/tests.rs"]
mod tests;
