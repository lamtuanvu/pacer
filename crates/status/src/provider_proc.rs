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
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Output cap per stream (`MAX_OUTPUT`).
pub const MAX_OUTPUT: usize = 1_048_576;
const GRACE: Duration = Duration::from_millis(100);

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
}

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

/// Reads one stream up to `cap` bytes; flags `big` and keeps draining nothing past the cap.
fn drain(
    mut stream: impl Read,
    cap: usize,
    big: Arc<AtomicBool>,
    mut on_line: impl FnMut(&str),
) -> Vec<u8> {
    let mut all = Vec::new();
    let mut pending = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if all.len() + n > cap {
                    big.store(true, Ordering::SeqCst);
                    break;
                }
                all.extend_from_slice(&chunk[..n]);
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
    all
}

/// Runs the command; `None` when its executable is not on `PATH` (the caller reports the
/// `not found` text the plugin host gave: exit 127).
pub fn run(ctx: &Ctx, command: Call<'_>) -> Option<Output> {
    let name = command.argv.first()?;
    let search = ctx.env.get("PATH").map(String::as_str).unwrap_or_default();
    let path = on_path(search, name)?;
    let exchange = command.exchange;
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
    let out_handle = child.stdout.take().map(|stream| {
        let (big, answered, done) = (big.clone(), answered.clone(), done_tx.clone());
        std::thread::spawn(move || {
            let bytes = drain(stream, cap_out, big, |line| {
                if let Some(check) = answered_fn
                    && check(line)
                {
                    answered.store(true, Ordering::SeqCst);
                }
            });
            let _ = done.send(());
            bytes
        })
    });
    let err_handle = child.stderr.take().map(|stream| {
        let (big, done) = (big.clone(), done_tx.clone());
        std::thread::spawn(move || {
            let bytes = drain(stream, MAX_OUTPUT, big, |_| {});
            let _ = done.send(());
            bytes
        })
    });
    drop(done_tx);

    let start = Instant::now();
    let mut timed_out = false;
    let mut term_at: Option<Instant> = None;
    let status = loop {
        if answered.load(Ordering::SeqCst) {
            stdin = None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        let stop_wanted = start.elapsed() >= command.timeout || big.load(Ordering::SeqCst);
        if stop_wanted && term_at.is_none() {
            timed_out = !big.load(Ordering::SeqCst);
            signal_group(pgid, Signal::SIGTERM);
            term_at = Some(Instant::now());
        }
        if term_at.is_some_and(|at| at.elapsed() >= GRACE) {
            signal_group(pgid, Signal::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    drop(stdin);
    // A descendant that kept the pipes open outlives its leader: stop its group, which still
    // exists while any member does, then collect what was written.
    let closed = |rx: &mpsc::Receiver<()>, n: usize| (0..n).all(|_| rx.recv_timeout(GRACE).is_ok());
    let streams = usize::from(out_handle.is_some()) + usize::from(err_handle.is_some());
    if !closed(&done_rx, streams) {
        signal_group(pgid, Signal::SIGKILL);
        let _ = closed(&done_rx, streams);
    }
    let join = |handle: Option<std::thread::JoinHandle<Vec<u8>>>| {
        handle
            .and_then(|h| h.join().ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let (stdout, stderr) = (join(out_handle), join(err_handle));
    let too_large = big.load(Ordering::SeqCst);
    Some(Output {
        code: if timed_out {
            124
        } else {
            status.and_then(|s| s.code()).unwrap_or(1)
        },
        stdout,
        stderr,
        timed_out,
        too_large,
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
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testkit::stub;
    use super::*;

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx {
            home: dir.to_path_buf(),
            pacer_home: dir.join("pacer"),
            env: HashMap::from([("PATH".into(), format!("{}:/usr/bin:/bin", dir.display()))]),
            now: 0.0,
        }
    }

    #[test]
    fn a_quiet_stub_returns_its_output_and_code() {
        let dir = tempfile::tempdir().unwrap();
        stub(dir.path(), "tool", "echo out; echo err >&2; exit 3");
        let c = ctx(dir.path());
        let out = run(
            &c,
            Call {
                argv: &["tool"],
                env: minimal_environment(&c.env, "tool"),
                timeout: Duration::from_secs(5),
                exchange: None,
            },
        )
        .unwrap();
        assert_eq!(
            (out.code, out.stdout.trim(), out.stderr.trim()),
            (3, "out", "err")
        );
        assert!(!out.timed_out);
    }

    #[test]
    fn a_missing_executable_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        assert!(
            run(
                &c,
                Call {
                    argv: &["no-such-tool"],
                    env: HashMap::new(),
                    timeout: Duration::from_secs(1),
                    exchange: None,
                },
            )
            .is_none()
        );
    }

    #[test]
    fn a_timeout_stops_the_child_and_its_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        stub(
            dir.path(),
            "tool",
            &format!("sleep 30 &\necho $$ $! > {}\nwait", pids.display()),
        );
        let c = ctx(dir.path());
        let mut wait = 300;
        let out = loop {
            let out = run(
                &c,
                Call {
                    argv: &["tool"],
                    env: minimal_environment(&c.env, "tool"),
                    timeout: Duration::from_millis(wait),
                    exchange: None,
                },
            )
            .unwrap();
            // A loaded host may stop the stub before it wrote its pids: wait longer.
            if pids.exists() || wait > 10_000 {
                break out;
            }
            wait *= 3;
        };
        assert!(out.timed_out);
        let text = std::fs::read_to_string(&pids).unwrap();
        for pid in text.split_whitespace() {
            let pid: i32 = pid.parse().unwrap();
            assert!(
                nix::sys::signal::kill(Pid::from_raw(pid), None).is_err(),
                "pid {pid} is still alive"
            );
        }
    }

    #[test]
    fn the_secret_environment_is_not_passed() {
        let mut env = HashMap::new();
        env.insert("PATH".to_string(), "/usr/bin".to_string());
        env.insert("PACER_TOKEN".to_string(), "x".to_string());
        env.insert("ARK_API_KEY".to_string(), "k".to_string());
        assert!(!minimal_environment(&env, "opencode").contains_key("PACER_TOKEN"));
        assert!(minimal_environment(&env, "arkcli").contains_key("ARK_API_KEY"));
        assert!(!minimal_environment(&env, "opencode").contains_key("ARK_API_KEY"));
    }
}
