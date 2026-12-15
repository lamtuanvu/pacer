//! One page of a task's log (`task.log` and the follow stream, design W8).
//!
//! A native attempt writes `protocol.jsonl`; the page is a text rendering of its complete lines
//! (`pacer_agents::render`) and the `stdout` offset counts journal bytes. A run directory without a
//! journal and `launch.json` was written by the TypeScript release: its `stdout` file is returned
//! as written (F1). `stderr` is always the file's own bytes.
#![allow(clippy::result_large_err)] // CoreError is the public API error, by value.
use pacer_agents::render::render;
use pacer_exec::driver::JournalLine;
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const PAGE: u64 = 256 * 1024;
const TERMINAL: &[&str] = &[
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

pub struct Page {
    pub stdout: String,
    pub stderr: String,
    pub next_stdout: u64,
    pub next_stderr: u64,
    pub done: bool,
    pub source: String,
}

/// The page of `task` (a stored task record) at the two offsets.
pub fn read_page(task: &Value, stdout_offset: u64, stderr_offset: u64) -> Result<Page, CoreError> {
    let run_dir = task
        .pointer("/run/dir")
        .and_then(Value::as_str)
        .map(Path::new);
    let last_log = task
        .get("attempts")
        .and_then(Value::as_array)
        .and_then(|attempts| attempts.last())
        .and_then(|attempt| attempt.get("log"))
        .and_then(Value::as_str);
    // A native attempt keeps its journal in the run directory. A settled task no longer names the
    // run, but its attempt log (the wrapper's `stderr`) sits in the same directory.
    let native_dir = run_dir
        .into_iter()
        .chain(last_log.and_then(|log| Path::new(log).parent()))
        .find(|dir| dir.join("protocol.jsonl").exists() || dir.join("launch.json").exists());
    let out_file: Option<PathBuf> = match (native_dir, run_dir) {
        (Some(dir), _) => Some(dir.join("protocol.jsonl")),
        (None, Some(dir)) => Some(dir.join("stdout")),
        (None, None) => last_log.map(PathBuf::from),
    };
    let err_file = native_dir.or(run_dir).map(|dir| dir.join("stderr"));
    let source_input = serde_json::json!([
        out_file.as_ref().map(|p| p.to_string_lossy().into_owned()),
        err_file.as_ref().map(|p| p.to_string_lossy().into_owned())
    ]);
    let source = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&source_input).unwrap_or_default())
    );
    let (stdout, next_stdout) = match (&out_file, native_dir) {
        (Some(file), Some(dir)) => rendered(file, &driver_of(dir), stdout_offset)?,
        _ => read_from(out_file.as_deref(), stdout_offset)?,
    };
    let (stderr, next_stderr) = if err_file.is_some() {
        read_from(err_file.as_deref(), stderr_offset)?
    } else {
        (String::new(), 0)
    };
    let done = task
        .get("state")
        .and_then(Value::as_str)
        .is_some_and(|state| TERMINAL.contains(&state))
        || native_dir.or(run_dir).is_some_and(|dir| {
            std::fs::read_to_string(dir.join("exit"))
                .ok()
                .is_some_and(|s| finite_js_number(&s))
        });
    Ok(Page {
        stdout,
        stderr,
        next_stdout,
        next_stderr,
        done,
        source,
    })
}

/// The driver id `launch.json` records; unknown when it cannot be read.
fn driver_of(dir: &Path) -> String {
    std::fs::read(dir.join("launch.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|launch| launch.get("driver")?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Renders the complete journal lines in the next page of at most [`PAGE`] bytes. A torn or
/// damaged line is skipped. An unfinished last line waits for the next read, unless the page holds
/// no line break at all and is full: such a line is longer than a page; it is skipped with a note.
fn rendered(file: &Path, driver: &str, offset: u64) -> Result<(String, u64), CoreError> {
    let io = |error: std::io::Error| CoreError::new(Code::Internal, error.to_string());
    let mut file = match File::open(file) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((String::new(), offset));
        }
        Err(error) => return Err(io(error)),
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return Ok((String::new(), offset));
    }
    let mut bytes = Vec::new();
    file.take(PAGE).read_to_end(&mut bytes).map_err(io)?;
    let oversized = !bytes.contains(&b'\n') && bytes.len() as u64 == PAGE;
    let used = match bytes.iter().rposition(|b| *b == b'\n') {
        Some(end) => end + 1,
        None if oversized => bytes.len(),
        None => 0,
    };
    let lines: Vec<JournalLine> = bytes[..used]
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect();
    let mut text = render(driver, &lines);
    if oversized {
        text = format!("[skipped {used} bytes of a line longer than a page]\n");
    }
    Ok((text, offset + used as u64))
}

fn read_from(file: Option<&Path>, offset: u64) -> Result<(String, u64), CoreError> {
    let Some(path) = file else {
        return Ok((String::new(), offset));
    };
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((String::new(), offset));
        }
        Err(error) => return Err(CoreError::new(Code::Internal, error.to_string())),
    };
    if let Err(error) = file.seek(SeekFrom::Start(offset)) {
        // Some filesystems reject seeks beyond their maximum file size.
        // A regular file already shorter than the offset has no bytes there.
        if error.kind() == std::io::ErrorKind::InvalidInput
            && file
                .metadata()
                .is_ok_and(|m| m.is_file() && offset >= m.len())
        {
            return Ok((String::new(), offset));
        }
        return Err(CoreError::new(Code::Internal, error.to_string()));
    }
    let mut bytes = vec![0; 256 * 1024];
    let n = file
        .read(&mut bytes)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    Ok((
        String::from_utf8_lossy(&bytes[..n]).into_owned(),
        offset + n as u64,
    ))
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c| {
        matches!(c,
            '\u{0009}'..='\u{000D}' | '\u{0020}' | '\u{00A0}' | '\u{1680}' |
            '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' |
            '\u{205F}' | '\u{3000}' | '\u{FEFF}'
        )
    })
}

fn finite_js_number(text: &str) -> bool {
    let text = js_trim(text);
    if text.is_empty() {
        return false;
    }
    let radix = [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ]
    .into_iter()
    .find_map(|(prefix, radix)| text.strip_prefix(prefix).map(|digits| (digits, radix)));
    if let Some((digits, radix)) = radix {
        if digits.is_empty() {
            return false;
        }
        let mut value = 0.0_f64;
        for digit in digits.chars() {
            let Some(digit) = digit.to_digit(radix) else {
                return false;
            };
            value = value * f64::from(radix) + f64::from(digit);
            if !value.is_finite() {
                return false;
            }
        }
        return true;
    }
    text.parse::<f64>().is_ok_and(f64::is_finite)
}

#[cfg(test)]
mod tests;
