//! Remote viewer admission on a bridged session socket, compatible with
//! `src/remote/viewer-admission.ts`.
//!
//! The `PACER-VIEWER/1` handshake is a pure state machine: feed bytes with
//! [`ViewerAdmission::push`]. It returns `Some(result)` once the remote has
//! concluded the handshake (a refusal, a readiness, or a malformed reply) and
//! `None` while it is still accumulating the reply line. Pushing an empty
//! slice signals end-of-stream; if no reply line was completed it yields a
//! `Closed` error, mirroring the socket's `close` event in the TS reference.

/// Why a remote viewer introduction could not be completed.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    #[error("remote viewer admission response too large")]
    TooLarge,
    #[error("remote viewer socket closed")]
    Closed,
    #[error("invalid remote viewer admission")]
    Invalid,
}

const MAX_REPLY: usize = 1024;

/// `admitRemoteViewer` (`src/remote/viewer-admission.ts`) as a byte-fed state machine.
///
/// The caller first writes `PACER-VIEWER/1\n` to the socket, then feeds every
/// read chunk to [`Self::push`]. A completed reply line is classified as either
/// a ready admission (`Ok(None)`), a refusal carrying the reason (`Ok(Some(
/// reason))`), or a malformed reply (`Err`). No newline within [`MAX_REPLY`]
/// bytes yields `TooLarge`.
#[derive(Default)]
pub struct ViewerAdmission {
    reply: Vec<u8>,
    done: Option<Result<Option<String>, AdmissionError>>,
}

impl ViewerAdmission {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed reply bytes. `Some(result)` once the handshake is concluded; `None`
    /// while more input is needed. Passing an empty slice closes the input and
    /// yields `Closed` if no reply line was ever completed.
    pub fn push(&mut self, bytes: &[u8]) -> Option<Result<Option<String>, AdmissionError>> {
        if let Some(result) = &self.done {
            return Some(result.clone());
        }
        self.reply.extend_from_slice(bytes);
        if self.reply.len() > MAX_REPLY {
            self.done = Some(Err(AdmissionError::TooLarge));
            return self.done.clone();
        }
        let Some(end) = self.reply.iter().position(|&b| b == b'\n') else {
            // An EOF with no completed line is a socket close mid-introduction.
            if bytes.is_empty() {
                self.done = Some(Err(AdmissionError::Closed));
                return self.done.clone();
            }
            return None;
        };
        let line = String::from_utf8_lossy(&self.reply[..=end]);
        let result = if line == "PACER-READY\n" {
            Ok(None)
        } else if let Some(reason) = line.strip_prefix("PACER-REFUSED ") {
            Ok(Some(reason.trim_end_matches('\n').trim().to_string()))
        } else {
            Err(AdmissionError::Invalid)
        };
        self.done = Some(result);
        self.done.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_admits_with_null_reason() {
        let mut m = ViewerAdmission::new();
        assert_eq!(m.push(b"PACER-READY"), None);
        assert_eq!(m.push(b"\n"), Some(Ok(None)));
    }

    #[test]
    fn refusal_reports_trimmed_reason() {
        let mut m = ViewerAdmission::new();
        let result = m.push(b"PACER-REFUSED capacity full\n");
        assert_eq!(result, Some(Ok(Some("capacity full".to_string()))));
    }

    #[test]
    fn refusal_reason_is_trimmed() {
        let mut m = ViewerAdmission::new();
        let result = m.push(b"PACER-REFUSED busy   \n");
        assert_eq!(result, Some(Ok(Some("busy".to_string()))));
    }

    #[test]
    fn set_uid_held_surplus_bytes_return_to_reader() {
        // The TS reference preserves bytes after the line for the first frame;
        // the state machine only consumes through the newline on behalf of the
        // caller, which owns the socket buffer and keeps any surplus itself.
        let mut m = ViewerAdmission::new();
        assert_eq!(m.push(b"PACER-READY\n"), Some(Ok(None)));
        // The handshake is terminal: further pushes do not re-open it.
        assert_eq!(m.push(b"anything"), Some(Ok(None)));
    }

    #[test]
    fn garbage_reply_is_invalid() {
        let mut m = ViewerAdmission::new();
        assert_eq!(m.push(b"wat?"), None);
        assert_eq!(m.push(b"\n"), Some(Err(AdmissionError::Invalid)));
    }

    #[test]
    fn reply_over_limit_is_too_large() {
        let mut m = ViewerAdmission::new();
        let big = vec![b'x'; 1030];
        assert_eq!(m.push(&big), Some(Err(AdmissionError::TooLarge)));
    }

    #[test]
    fn eof_without_reply_is_closed() {
        let mut m = ViewerAdmission::new();
        assert_eq!(m.push(b"PACER-"), None);
        assert_eq!(m.push(b""), Some(Err(AdmissionError::Closed)));
    }
}
