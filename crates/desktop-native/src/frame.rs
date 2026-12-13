//! Length-prefixed JSON frames: a `u32` big-endian length, then that many bytes of JSON.
//! The length is 1 to [`MAX_FRAME_BYTES`] (`ota/wire.rs`, `ota/control.rs`, `adapter.ts`).
use serde_json::Value;
use std::io::{ErrorKind, Read, Write};

pub const MAX_FRAME_BYTES: usize = 262_144;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    /// A malformed, oversized or truncated frame. Never carries peer bytes.
    #[error("native frame rejected")]
    Invalid,
    #[error("native channel I/O failed")]
    Io,
    #[error("native channel timed out")]
    Timeout,
}

fn io_error(error: &std::io::Error) -> FrameError {
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => FrameError::Timeout,
        _ => FrameError::Io,
    }
}

/// A socket reader with one absolute deadline across every read (TS arms one timer per phase,
/// `setTimeout(() => peer.close(), 10_000)`), so a peer trickling bytes cannot hold it open.
pub struct Deadline<'a> {
    stream: &'a std::os::unix::net::UnixStream,
    until: std::time::Instant,
}

impl<'a> Deadline<'a> {
    pub fn new(stream: &'a std::os::unix::net::UnixStream, until: std::time::Instant) -> Self {
        Self { stream, until }
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .until
            .saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(remaining))?;
        let mut stream = self.stream;
        stream.read(buffer)
    }
}

/// Reads one frame from `stream`; the whole frame must arrive before `until`.
pub fn read_value_until(
    stream: &std::os::unix::net::UnixStream,
    until: std::time::Instant,
) -> Result<Option<Value>, FrameError> {
    read_value(&mut Deadline::new(stream, until))
}

/// Reads one frame's payload. A clean end of stream before the first header byte is
/// `Ok(None)`; an end inside a header or body is `Invalid`. Reads exactly the declared body
/// and never allocates more than [`MAX_FRAME_BYTES`].
pub fn read_payload(reader: &mut impl Read) -> Result<Option<Vec<u8>>, FrameError> {
    let mut header = [0_u8; 4];
    loop {
        match reader.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_error(&error)),
        }
    }
    read_rest(reader, &mut header[1..])?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(FrameError::Invalid);
    }
    let mut payload = vec![0_u8; length];
    read_rest(reader, &mut payload)?;
    Ok(Some(payload))
}

fn read_rest(reader: &mut impl Read, buffer: &mut [u8]) -> Result<(), FrameError> {
    reader
        .read_exact(buffer)
        .map_err(|error| match error.kind() {
            ErrorKind::UnexpectedEof => FrameError::Invalid,
            _ => io_error(&error),
        })
}

/// Reads one frame and parses it as JSON (UTF-8 only).
pub fn read_value(reader: &mut impl Read) -> Result<Option<Value>, FrameError> {
    match read_payload(reader)? {
        None => Ok(None),
        Some(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| FrameError::Invalid),
    }
}

/// Encodes one frame, refusing a payload over the cap before any byte is written.
pub fn encode(value: &impl serde::Serialize) -> Result<Vec<u8>, FrameError> {
    let mut buffer = Capped(Vec::with_capacity(256));
    serde_json::to_writer(&mut buffer, value).map_err(|_| FrameError::Invalid)?;
    let payload = buffer.0;
    if payload.is_empty() {
        return Err(FrameError::Invalid);
    }
    let length = u32::try_from(payload.len()).map_err(|_| FrameError::Invalid)?;
    let mut bytes = Vec::with_capacity(payload.len() + 4);
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

pub fn write_value(
    writer: &mut impl Write,
    value: &impl serde::Serialize,
) -> Result<(), FrameError> {
    let bytes = encode(value)?;
    writer.write_all(&bytes).map_err(|error| io_error(&error))?;
    writer.flush().map_err(|error| io_error(&error))
}

/// Caps serialization itself, so an oversized message is never fully built.
struct Capped(Vec<u8>);
impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_FRAME_BYTES - self.0.len() {
            return Err(std::io::Error::from(ErrorKind::InvalidData));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_round_trip_and_leave_the_next_frame_untouched() {
        let mut bytes = encode(&json!({"a":1})).unwrap_or_default();
        bytes.extend(encode(&json!({"b":2})).unwrap_or_default());
        let mut input = bytes.as_slice();
        assert_eq!(read_value(&mut input), Ok(Some(json!({"a":1}))));
        assert_eq!(read_value(&mut input), Ok(Some(json!({"b":2}))));
        assert_eq!(read_value(&mut input), Ok(None));
    }

    #[test]
    fn bounds_and_truncation_are_invalid() {
        assert_eq!(
            read_payload(&mut [0, 0, 0, 0].as_slice()),
            Err(FrameError::Invalid)
        );
        let over = u32::try_from(MAX_FRAME_BYTES + 1)
            .unwrap_or(u32::MAX)
            .to_be_bytes();
        assert_eq!(read_payload(&mut over.as_slice()), Err(FrameError::Invalid));
        assert_eq!(
            read_payload(&mut u32::MAX.to_be_bytes().as_slice()),
            Err(FrameError::Invalid)
        );
        assert_eq!(
            read_payload(&mut [0, 0].as_slice()),
            Err(FrameError::Invalid)
        );
        assert_eq!(
            read_payload(&mut [0, 0, 0, 5, b'{'].as_slice()),
            Err(FrameError::Invalid)
        );
        assert_eq!(
            read_value(&mut [0, 0, 0, 1, b'{'].as_slice()),
            Err(FrameError::Invalid)
        );
        let big = "x".repeat(MAX_FRAME_BYTES);
        assert_eq!(encode(&json!({ "a": big })), Err(FrameError::Invalid));
        let fits = "x".repeat(MAX_FRAME_BYTES - 2);
        assert!(encode(&json!(fits)).is_ok());
    }

    #[test]
    fn a_trickled_frame_times_out_at_the_absolute_deadline() {
        use std::io::Write;
        use std::time::{Duration, Instant};
        let (reader, mut writer) =
            std::os::unix::net::UnixStream::pair().unwrap_or_else(|_| unreachable!());
        let trickle = std::thread::spawn(move || {
            let _ = writer.write_all(&[0, 0, 0, 100]);
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(100));
                if writer.write_all(b" ").is_err() {
                    return;
                }
            }
        });
        let started = Instant::now();
        let until = started + Duration::from_millis(500);
        assert_eq!(read_value_until(&reader, until), Err(FrameError::Timeout));
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(500) && elapsed < Duration::from_millis(900));
        drop(reader);
        let _ = trickle.join();
    }
}
