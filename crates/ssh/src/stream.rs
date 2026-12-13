//! The duplex session stream (`plugins/pacer-ssh/session-stream.ts`): one `ssh` child whose
//! stdout is the payload after the marker line and whose stdin takes input frames.

use crate::{
    error::{Result, SshError},
    host::BEGIN,
    proc,
};
use std::{
    ffi::OsString,
    io::{Read, Write},
    process::{Child, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    thread,
    time::{Duration, Instant},
};

pub const MAX_FRAME: usize = 65_536;
const GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub bytes: Vec<u8>,
    pub eof: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseReceipt {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// We ended the process (it did not exit on its own).
    pub terminated: bool,
}

/// Drops login-shell chatter and the marker line, then passes bytes through.
#[derive(Default)]
struct Framer {
    prefix: Vec<u8>,
    framed: bool,
    line_start: bool,
}

impl Framer {
    fn new() -> Self {
        Self {
            line_start: true,
            ..Self::default()
        }
    }

    fn take(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.framed {
            return chunk.to_vec();
        }
        let marker = BEGIN.as_bytes();
        let mut bytes = std::mem::take(&mut self.prefix);
        bytes.extend_from_slice(chunk);
        let mut i = 0;
        while i < bytes.len() {
            if self.line_start && bytes[i] == marker[0] {
                let rest = &bytes[i..];
                if rest.len() < marker.len() && marker.starts_with(rest) {
                    self.prefix = rest.to_vec();
                    break;
                }
                if rest.starts_with(marker) {
                    self.framed = true;
                    return rest[marker.len()..].to_vec();
                }
            }
            self.line_start = bytes[i] == b'\n';
            i += 1;
        }
        Vec::new()
    }
}

pub struct SessionStream {
    child: Option<Child>,
    input: Option<SyncSender<Vec<u8>>>,
    output: Receiver<Vec<u8>>,
    framer: Framer,
    eof: bool,
    deadline: Instant,
    cleanup: Vec<String>,
    env: Vec<(OsString, OsString)>,
    total: u64,
}

impl SessionStream {
    pub(crate) fn open(
        argv: Vec<String>,
        cleanup: Vec<String>,
        env: Vec<(OsString, OsString)>,
        lifetime: Duration,
    ) -> Result<Self> {
        let mut cmd = proc::command(&argv, &env)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn()?;
        let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            proc::kill_group(&mut child);
            let _ = child.wait();
            return Err(SshError::Io("session pipes unavailable".into()));
        };
        let (out_tx, output) = sync_channel::<Vec<u8>>(16);
        thread::spawn(move || {
            let mut buf = vec![0u8; MAX_FRAME];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let (input, in_rx) = sync_channel::<Vec<u8>>(8);
        thread::spawn(move || {
            while let Ok(bytes) = in_rx.recv() {
                if stdin
                    .write_all(&bytes)
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            child: Some(child),
            input: Some(input),
            output,
            framer: Framer::new(),
            eof: false,
            deadline: Instant::now() + lifetime,
            cleanup,
            env,
            total: 0,
        })
    }

    /// Payload bytes delivered so far.
    pub fn bytes(&self) -> u64 {
        self.total
    }

    /// The marker line has been seen.
    pub fn framed(&self) -> bool {
        self.framer.framed
    }

    /// Wait up to `wait` for payload bytes. An empty frame with `eof: false` means nothing
    /// arrived in time. Once the child has ended the frame says `eof: true`, and the
    /// multiplexing master behind the control path is stopped.
    pub fn read(&mut self, wait: Duration) -> Result<Frame> {
        if self.eof {
            return Ok(Frame {
                bytes: vec![],
                eof: true,
            });
        }
        let until = Instant::now() + wait;
        loop {
            if Instant::now() >= self.deadline {
                self.kill();
                return Err(SshError::Timeout);
            }
            let slice = until
                .min(self.deadline)
                .saturating_duration_since(Instant::now());
            match self
                .output
                .recv_timeout(slice.max(Duration::from_millis(1)))
            {
                Ok(chunk) => {
                    let bytes = self.framer.take(&chunk);
                    if !bytes.is_empty() {
                        self.total += bytes.len() as u64;
                        return Ok(Frame { bytes, eof: false });
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= until {
                        return Ok(Frame {
                            bytes: vec![],
                            eof: false,
                        });
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.eof = true;
                    self.release_control();
                    return Ok(Frame {
                        bytes: vec![],
                        eof: true,
                    });
                }
            }
        }
    }

    /// Queue input for the remote session (at most 64 KiB per frame).
    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() || bytes.len() > MAX_FRAME {
            return Err(SshError::TooLarge("session input frame".into()));
        }
        let Some(input) = self.input.as_ref() else {
            return Err(SshError::Io("session input closed".into()));
        };
        let mut pending = bytes.to_vec();
        loop {
            match input.try_send(pending) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Disconnected(_)) => {
                    return Err(SshError::Io("session input closed".into()));
                }
                Err(TrySendError::Full(back)) => {
                    if Instant::now() >= self.deadline {
                        return Err(SshError::Timeout);
                    }
                    pending = back;
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    fn kill(&mut self) {
        if let Some(child) = self.child.as_mut() {
            proc::kill_group(child);
        }
    }

    /// Stop the multiplexing master. Best effort, bounded, never fails the caller.
    fn release_control(&mut self) {
        if self.cleanup.is_empty() {
            return;
        }
        let argv = std::mem::take(&mut self.cleanup);
        let mut spec = proc::Spec::new(argv, Duration::from_secs(5), 4096);
        spec.env = self.env.clone();
        let _ = proc::run(spec);
    }

    /// End the session. Gracefully: close stdin and give the child a few seconds to exit;
    /// otherwise (or after the grace) kill its process group. Idempotent only once.
    pub fn close(&mut self, graceful: bool) -> Result<CloseReceipt> {
        let Some(mut child) = self.child.take() else {
            return Err(SshError::Io("session stream already closed".into()));
        };
        self.input = None;
        let mut terminated = false;
        let status = if graceful {
            let end = Instant::now() + GRACE;
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= end {
                    terminated = true;
                    proc::kill_group(&mut child);
                    break child.wait()?;
                }
                thread::sleep(Duration::from_millis(5));
            }
        } else {
            let done = child.try_wait()?;
            match done {
                Some(status) => status,
                None => {
                    terminated = true;
                    proc::kill_group(&mut child);
                    child.wait()?
                }
            }
        };
        self.eof = true;
        self.release_control();
        use std::os::unix::process::ExitStatusExt;
        Ok(CloseReceipt {
            code: status.code(),
            signal: status.signal(),
            terminated,
        })
    }

    /// Read to the end of the session, hand each payload chunk to `on_chunk` with its sequence
    /// number, then close and require a clean remote exit. Returns the payload byte count.
    pub fn pump(mut self, mut on_chunk: impl FnMut(u64, &[u8]) -> Result<()>) -> Result<u64> {
        let mut sequence = 0;
        let result = (|| {
            loop {
                let frame = self.read(Duration::from_secs(1))?;
                if !frame.bytes.is_empty() {
                    on_chunk(sequence, &frame.bytes)?;
                    sequence += 1;
                }
                if frame.eof {
                    break;
                }
            }
            if !self.framed() {
                return Err(SshError::NoPayload);
            }
            let receipt = self.close(true)?;
            if receipt.code != Some(0) || receipt.signal.is_some() || receipt.terminated {
                return Err(SshError::Io(
                    "SSH session ended without a clean remote exit".into(),
                ));
            }
            Ok(self.total)
        })();
        if result.is_err() && self.child.is_some() {
            let _ = self.close(false);
        }
        result
    }
}

impl Drop for SessionStream {
    fn drop(&mut self) {
        if self.child.is_some() {
            let _ = self.close(false);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_framer_drops_chatter_and_split_markers() {
        let mut f = Framer::new();
        assert!(f.take(b"welcome\n__PACER_").is_empty());
        assert_eq!(f.take(b"BEGIN__\nabc"), b"abc");
        assert_eq!(f.take(b"__PACER_BEGIN__\n"), b"__PACER_BEGIN__\n");
        let mut g = Framer::new();
        assert!(g.take(b"x__PACER_BEGIN__\n").is_empty());
        assert!(!g.framed);
    }
}
