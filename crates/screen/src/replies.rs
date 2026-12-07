//! Query replies emitted by the screen engine.

use serde::{Deserialize, Serialize};

/// OSC 10 answer (foreground color query). Matches `scripts/replay-gate/oracle.ts`.
pub const OSC_10_ANSWER: &str = "\x1b]10;rgb:ffff/ffff/ffff\x1b\\";
/// OSC 11 answer (background color query). Matches `scripts/replay-gate/oracle.ts`.
pub const OSC_11_ANSWER: &str = "\x1b]11;rgb:0000/0000/0000\x1b\\";

/// A reply from the terminal to a query (DA1, DA2, DSR, CPR, OSC 10/11 "?" answers).
/// `cursor_report` is true when the reply matches `^\x1b\[\d+;\d+R$` (CPR).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub bytes: Vec<u8>,
    pub cursor_report: bool,
}

impl Reply {
    /// Create a reply from a text string.
    pub fn text(s: &str) -> Self {
        Self {
            bytes: s.as_bytes().to_vec(),
            cursor_report: Self::is_cursor_report(s.as_bytes()),
        }
    }

    /// Create a reply from raw bytes.
    pub fn raw(bytes: Vec<u8>) -> Self {
        let cursor_report = Self::is_cursor_report(&bytes);
        Self { bytes, cursor_report }
    }

    /// Check if a byte slice is a cursor position report (CPR).
    pub fn is_cursor_report(bytes: &[u8]) -> bool {
        // Matches ^\x1b\[\d+;\d+R$
        if bytes.len() < 6 {
            return false;
        }
        if bytes[0] != 0x1b || bytes[1] != b'[' {
            return false;
        }
        let mut i = 2;
        // First number
        let mut has_digit = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || i >= bytes.len() || bytes[i] != b';' {
            return false;
        }
        i += 1;
        // Second number
        has_digit = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || i >= bytes.len() || bytes[i] != b'R' {
            return false;
        }
        i + 1 == bytes.len()
    }
}