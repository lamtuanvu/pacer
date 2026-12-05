//! Viewer-side frame rendering (`src/session/attach.ts` `renderSessionFrame`).
use serde_json::Value;
use std::io::{self, Write};

pub const SNAPSHOT: u8 = 2;
pub const OUTPUT: u8 = 3;
pub const EXIT: u8 = 7;

pub fn render_session_frame(
    frame_type: u8,
    data: &[u8],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<bool> {
    match frame_type {
        SNAPSHOT => {
            let snapshot: Value = serde_json::from_slice(data)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let scrollback = snapshot["scrollbackAnsi"].as_str().unwrap_or("");
            let screen = snapshot["screenAnsi"].as_str().unwrap_or("");
            write!(stdout, "\x1b[0m\x1b[2J\x1b[H{scrollback}{screen}")?;
        }
        OUTPUT => stdout.write_all(data)?,
        EXIT => {
            if let Ok(exit) = serde_json::from_slice::<Value>(data)
                && let Some(reason) = exit["reason"].as_str()
            {
                let cleaned: String = reason
                    .chars()
                    .filter(|c| !matches!(c, '\0'..='\x1f' | '\x7f'))
                    .collect();
                writeln!(stderr, "{cleaned}")?;
            }
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}
