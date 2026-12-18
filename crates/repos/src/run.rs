use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// `ctx.run`'s result: a spawn failure is exit 127 with the error text, as `execProcess` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

const GRACE: Duration = Duration::from_secs(2);

fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    rx
}

/// Runs `argv` to completion in its own process group; on `timeout` the group is killed
/// (SIGKILL) and the output read so far is returned after a two second grace. Only the child
/// this call started is signalled.
pub fn run(argv: &[&str], cwd: Option<&Path>, timeout: Duration) -> RunOut {
    run_with_input(argv, cwd, None, timeout)
}

/// [`run`] with `input` written to the command's stdin, which is then closed.
pub fn run_with_input(
    argv: &[&str],
    cwd: Option<&Path>,
    input: Option<&str>,
    timeout: Duration,
) -> RunOut {
    let Some((program, args)) = argv.split_first() else {
        return failed("empty argv".to_owned());
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(error.to_string()),
    };
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let bytes = input.as_bytes().to_vec();
        thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&bytes);
        });
    }
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(137),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
            Ok(None) | Err(_) => {
                timed_out = true;
                if let Ok(pid) = i32::try_from(child.id()) {
                    let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break 137;
            }
        }
    };
    let grace = Instant::now() + GRACE;
    let take = |rx: Option<mpsc::Receiver<Vec<u8>>>| {
        let left = grace.saturating_duration_since(Instant::now());
        rx.and_then(|rx| rx.recv_timeout(left).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    RunOut {
        code: status,
        stdout: take(out),
        stderr: take(err),
        timed_out,
    }
}

fn failed(stderr: String) -> RunOut {
    RunOut {
        code: 127,
        stdout: String::new(),
        stderr,
        timed_out: false,
    }
}
