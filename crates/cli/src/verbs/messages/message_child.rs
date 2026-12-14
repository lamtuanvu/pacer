//! Supervision is installed only for the coexistence waited-send path. Tokio's
//! safe signal streams avoid custom signal handlers; no other verb runs this loop.
use std::{
    io::{self, Read},
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, Output, Stdio},
    time::Duration,
};

use nix::{
    sys::signal::{SigSet, SigmaskHow, Signal, killpg},
    unistd::{Pid, getpgrp, getpid},
};

struct OwnedCore {
    child: Option<Child>,
    watchdog: Child,
}

struct ThreadSignalMask(SigSet);
impl Drop for ThreadSignalMask {
    fn drop(&mut self) {
        let _ = self.0.thread_set_mask();
    }
}

fn spawn_watchdog() -> io::Result<OwnedCore> {
    let executable = std::env::current_exe()?;
    let mut blocked = SigSet::empty();
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        blocked.add(signal);
    }
    // The watchdog inherits this mask across exec, so forwarded cancellation
    // cannot kill it, even before it starts reading the lifeline. Restore this
    // thread's mask before spawning the core; its dispositions stay unchanged.
    let previous = ThreadSignalMask(blocked.thread_swap_mask(SigmaskHow::SIG_BLOCK)?);
    let owned = Command::new(executable)
        .arg("_msg-wait-lifeline")
        .env("PACER_CORE", "off")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|watchdog| OwnedCore {
            child: None,
            watchdog,
        });
    previous.0.thread_set_mask()?;
    drop(previous);
    owned
}
impl OwnedCore {
    fn signal(&self, signal: Signal) {
        let _ = killpg(Pid::from_raw(self.watchdog.id() as i32), signal);
    }
}
impl Drop for OwnedCore {
    fn drop(&mut self) {
        // Also runs on I/O errors or unwinding: neither the core nor descendants
        // may retain inherited pipes after the front door returns abnormally.
        self.signal(Signal::SIGKILL);
        if let Some(child) = &mut self.child {
            let _ = child.wait();
        }
        let _ = self.watchdog.wait();
    }
}

/// Internal helpers can only signal themselves or their own exclusively owned
/// process group. No caller-supplied PID, shell command or core is executed.
pub(crate) fn internal_wait(args: &[String]) -> Option<i32> {
    match args.first().map(String::as_str) {
        Some("_msg-wait-lifeline") if args.len() == 1 => {
            if getpid() != getpgrp() {
                return Some(2);
            }
            let mut byte = [0];
            let _ = io::stdin().read(&mut byte);
            let _ = killpg(getpgrp(), Signal::SIGKILL);
            Some(1)
        }
        _ => None,
    }
}

fn exit_signal(signal: i32) -> io::Error {
    // exec restores caught signals to their default disposition. Terminating
    // this replacement preserves WIFSIGNALED, rather than merely exiting 128+n.
    Command::new("/bin/kill")
        .args([format!("-{signal}"), std::process::id().to_string()])
        .exec()
}

pub(super) fn output(mut command: Command) -> io::Result<Output> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        use tokio::signal::unix::{SignalKind, signal};
        // Register before spawning so cancellation cannot race child creation.
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        // The watchdog owns the group before the core is created. Its stdin is
        // a CLOEXEC pipe held only by this front door. EOF (including SIGKILL or
        // abort of the door) kills the entire group. The core still inherits the
        // caller's real stdin, preserving TS's terminal/identity semantics.
        let mut owned = spawn_watchdog()?;
        owned.child = Some(command.process_group(owned.watchdog.id() as i32).stdout(Stdio::piped()).spawn()?);
        let mut stdout = owned.child.as_mut().and_then(|child| child.stdout.take())
            .ok_or_else(|| io::Error::other("missing core stdout"))?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).map(|_| bytes)
        });
        let mut cancellation = None;
        let mut deadline = None;
        let status = loop {
            if let Some(status) = owned.child.as_mut().ok_or_else(|| io::Error::other("missing core child"))?.try_wait()? {
                break status;
            }
            tokio::select! {
                _ = interrupt.recv() => { owned.signal(Signal::SIGINT); cancellation.get_or_insert(2); }
                _ = terminate.recv() => { owned.signal(Signal::SIGTERM); cancellation.get_or_insert(15); }
                _ = hangup.recv() => { owned.signal(Signal::SIGHUP); cancellation.get_or_insert(1); }
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if cancellation.is_some() {
                let end = deadline.get_or_insert_with(|| std::time::Instant::now() + Duration::from_secs(2));
                if std::time::Instant::now() >= *end {
                    owned.signal(Signal::SIGKILL);
                }
            }
        };
        // Stop any descendants before joining the stdout reader, even if the
        // direct child has already exited but its descendants hold the pipe.
        drop(owned);
        let stdout = reader.join().map_err(|_| io::Error::other("core stdout reader panicked"))??;
        if let Some(signal) = cancellation.or_else(|| status.signal()) {
            return Err(exit_signal(signal));
        }
        Ok(Output { status, stdout, stderr: Vec::new() })
    })
}
