//! The control socket's frames: one JSON object per line.
//!
//! Service to wrapper: `hello{from_seq}` (first; the wrapper replays the
//! journal from there, then streams), `send{msg}` (written to the agent and
//! journaled), `stop{grace_ms}`, `close` (end the agent's input). Wrapper to service: `line` (a journal line),
//! `live` (replay done), `exit`, `error`.

use crate::driver::JournalLine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, Write};

/// A turn is capped at 8 MiB (`too_large`); a frame line gets a little more.
pub const MAX_TURN_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_FRAME_BYTES: usize = MAX_TURN_BYTES + 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToWrapper {
    Hello {
        from_seq: u64,
    },
    Send {
        msg: Value,
    },
    Stop {
        grace_ms: u64,
    },
    /// End the agent's input (the done rule, R3-B2): the driver's `close`, then the wrapper
    /// drops the agent's stdin, so a CLI that waits for end-of-input finishes and exits.
    Close,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromWrapper {
    Line(JournalLine),
    /// Replay is done; `seq` is the last journal line sent so far.
    Live {
        seq: u64,
    },
    Exit {
        code: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

pub fn write_frame<T: Serialize>(out: &mut impl Write, frame: &T) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

/// Read one line of at most `MAX_FRAME_BYTES`; `Ok(None)` is end of stream.
/// An over-long line is an error (the connection is dropped).
pub fn read_line(reader: &mut impl BufRead) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let (done, used) = {
            let buf = match reader.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if buf.is_empty() {
                return Ok((!line.is_empty()).then_some(line));
            }
            match buf.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    line.extend_from_slice(&buf[..i]);
                    (true, i + 1)
                }
                None => {
                    line.extend_from_slice(buf);
                    (false, buf.len())
                }
            }
        };
        reader.consume(used);
        if line.len() > MAX_FRAME_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "frame too large",
            ));
        }
        if done {
            return Ok(Some(line));
        }
    }
}

pub fn read_frame<T: for<'de> Deserialize<'de>>(
    reader: &mut impl BufRead,
) -> std::io::Result<Option<T>> {
    match read_line(reader)? {
        None => Ok(None),
        Some(line) => serde_json::from_slice(&line)
            .map(Some)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_roundtrip() {
        let mut buf = Vec::new();
        write_frame(
            &mut buf,
            &ToWrapper::Send {
                msg: json!({"a": 1}),
            },
        )
        .unwrap();
        write_frame(&mut buf, &ToWrapper::Hello { from_seq: 3 }).unwrap();
        let mut r = std::io::Cursor::new(buf);
        assert_eq!(
            read_frame::<ToWrapper>(&mut r).unwrap(),
            Some(ToWrapper::Send {
                msg: json!({"a": 1})
            })
        );
        assert_eq!(
            read_frame::<ToWrapper>(&mut r).unwrap(),
            Some(ToWrapper::Hello { from_seq: 3 })
        );
        assert_eq!(read_frame::<ToWrapper>(&mut r).unwrap(), None);
    }

    #[test]
    fn an_unknown_frame_is_an_error() {
        let mut r = std::io::Cursor::new(b"{\"t\":\"nope\"}\n".to_vec());
        assert!(read_frame::<ToWrapper>(&mut r).is_err());
    }
}
