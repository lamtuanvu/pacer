//! The service's end of the control socket.
//!
//! Blocking `std` I/O; the async service calls it from `spawn_blocking`.

use crate::driver::{AdapterError, Channel, Dir};
use crate::frames::{FromWrapper, MAX_FRAME_BYTES, ToWrapper, write_frame};
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// Why a connect failed, in the terms recovery cares about (R45).
#[derive(Debug)]
pub enum ConnectError {
    /// `ENOENT`: no socket file.
    Absent,
    /// `ECONNREFUSED`: a socket file nobody listens on.
    Refused,
    Other(std::io::Error),
}

pub struct AttemptClient {
    stream: UnixStream,
    buf: Vec<u8>,
    /// The journal seq at `live`: ids are `s-<seq>-<n>`, so a new service
    /// life never reuses an id (B3). The wrapper also refuses duplicates.
    live_seq: u64,
    next_id: u64,
}

impl AttemptClient {
    pub fn connect(path: &Path) -> Result<Self, ConnectError> {
        match UnixStream::connect(path) {
            Ok(stream) => Ok(Self {
                stream,
                buf: Vec::new(),
                live_seq: 0,
                next_id: 0,
            }),
            Err(e) => Err(match e.kind() {
                std::io::ErrorKind::NotFound => ConnectError::Absent,
                std::io::ErrorKind::ConnectionRefused => ConnectError::Refused,
                _ => ConnectError::Other(e),
            }),
        }
    }

    pub fn hello(&mut self, from_seq: u64) -> std::io::Result<()> {
        self.frame(&ToWrapper::Hello { from_seq })
    }

    pub fn send(&mut self, msg: Value) -> std::io::Result<()> {
        self.frame(&ToWrapper::Send { msg })
    }

    pub fn stop(&mut self, grace_ms: u64) -> std::io::Result<()> {
        self.frame(&ToWrapper::Stop { grace_ms })
    }

    /// Ask the wrapper to close the agent's input (the done rule).
    pub fn close(&mut self) -> std::io::Result<()> {
        self.frame(&ToWrapper::Close)
    }

    fn frame(&mut self, frame: &ToWrapper) -> std::io::Result<()> {
        tolerate_closed_peer(self.stream.set_write_timeout(Some(Duration::from_secs(5))))?;
        write_frame(&mut self.stream, frame)
    }

    /// The next frame, `Ok(None)` on timeout. A closed connection is an
    /// `UnexpectedEof` error.
    pub fn next(&mut self, timeout: Duration) -> std::io::Result<Option<FromWrapper>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                let frame: FromWrapper = serde_json::from_slice(&line[..i])
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                if let FromWrapper::Live { seq } = &frame {
                    self.live_seq = *seq;
                }
                return Ok(Some(frame));
            }
            if self.buf.len() > MAX_FRAME_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "frame too large",
                ));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            // A closed peer's frames stay buffered; the read below returns
            // them without blocking, then end-of-file.
            tolerate_closed_peer(self.stream.set_read_timeout(Some(left)))?;
            let mut chunk = [0u8; 64 * 1024];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

/// On macOS, setting a socket timeout fails with `EINVAL` once the peer has
/// closed, even while its last frames (such as `exit`) are still buffered.
/// That error is not a failure: with the peer gone, a read never blocks (it
/// returns the buffered bytes, then end-of-file) and a write fails with
/// `EPIPE`. Any other error stands.
fn tolerate_closed_peer(set: std::io::Result<()>) -> std::io::Result<()> {
    match set {
        Err(e) if e.raw_os_error() == Some(nix::libc::EINVAL) => Ok(()),
        other => other,
    }
}

/// Lets a driver's `send_turn`, `answer` and `interrupt` run on the service
/// side: writes become `send` frames, reads are the agent's lines.
impl Channel for AttemptClient {
    fn write(&mut self, msg: &Value) -> Result<(), AdapterError> {
        Ok(self.send(msg.clone())?)
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<Value>, AdapterError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next(left)? {
                None => return Ok(None),
                Some(FromWrapper::Line(line)) if line.dir == Dir::Out => return Ok(Some(line.msg)),
                Some(FromWrapper::Exit { .. }) => return Err(AdapterError::Closed),
                // A refused message (`bad_id`, `too_large`, `agent_gone`, ...)
                // must not leave the driver waiting out its timeout.
                Some(FromWrapper::Error { code, message }) => {
                    return Err(AdapterError::Protocol(format!("{code}: {message}")));
                }
                Some(_) => {}
            }
        }
    }

    fn next_id(&mut self) -> String {
        self.next_id += 1;
        format!("s-{}-{}", self.live_seq, self.next_id)
    }
}

impl Drop for AttemptClient {
    fn drop(&mut self) {
        let _ = self.stream.flush();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn client(stream: UnixStream) -> AttemptClient {
        AttemptClient {
            stream,
            buf: Vec::new(),
            live_seq: 0,
            next_id: 0,
        }
    }

    // F1 (S1.20 review): the wrapper writes `exit` and closes before the
    // service reads. The frame must still arrive, then end-of-file.
    #[test]
    fn a_frame_written_before_the_peer_closed_is_still_read() {
        for _ in 0..50 {
            let (ours, mut theirs) = UnixStream::pair().unwrap();
            let mut c = client(ours);
            write_frame(
                &mut theirs,
                &FromWrapper::Exit {
                    code: 7,
                    failure: None,
                },
            )
            .unwrap();
            drop(theirs);
            match c.next(Duration::from_millis(200)).unwrap() {
                Some(FromWrapper::Exit { code, .. }) => assert_eq!(code, 7),
                other => panic!("{other:?}"),
            }
            let end = c.next(Duration::from_millis(200)).unwrap_err();
            assert_eq!(end.kind(), std::io::ErrorKind::UnexpectedEof);
            // Writing to the gone peer is an error, not a hang or a panic.
            assert!(c.stop(1).is_err());
        }
    }

    #[test]
    fn a_live_quiet_socket_still_times_out() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let mut c = client(ours);
        let start = Instant::now();
        assert!(c.next(Duration::from_millis(100)).unwrap().is_none());
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(90), "{took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
}
