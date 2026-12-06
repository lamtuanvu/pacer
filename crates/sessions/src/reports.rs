//! Port of `src/session/reports.ts:12-80` (report validation, read/write, held reports).
use crate::{files::atomic_replace_with, operations};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const VALID_READ_STATUSES: &[&str] = &["done", "failed", "needs-input", "running", "turn-ended"];
const VALID_WRITE_STATUSES: &[&str] = &["done", "failed", "needs-input", "running"];
const HELD_REPORT: &str = "held-report.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportSource {
    Agent,
    User,
}

impl ReportSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionReport {
    pub status: String,
    pub summary: String,
    #[serde(serialize_with = "crate::json_number::serialize_js_f64")]
    pub at: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    #[error("report status must be done, failed, needs-input or running")]
    InvalidStatus,
    #[error("report summary must contain 1–16000 characters")]
    InvalidSummary,
    #[error("failed to persist report: {0}")]
    Io(#[from] io::Error),
    #[error("failed to serialize report: {0}")]
    Json(#[from] serde_json::Error),
}

impl PartialEq for ReportError {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::InvalidStatus, Self::InvalidStatus)
                | (Self::InvalidSummary, Self::InvalidSummary)
        )
    }
}

pub fn clean_summary(summary: &str) -> String {
    let units: Vec<u16> = summary.encode_utf16().collect();
    String::from_utf16(&operations::clean_summary(&units)).unwrap_or_default()
}

fn is_terminal(status: &str) -> bool {
    status == "done" || status == "failed"
}

fn is_conversation(dir: &Path) -> bool {
    let Ok(bytes) = fs::read(dir.join("interactive.json")) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value.get("interactionMode").and_then(|v| v.as_str()) == Some("conversation")
}

fn parse_report_value(value: serde_json::Value) -> Option<SessionReport> {
    let mut obj = match value {
        serde_json::Value::Object(map) => map,
        _ => return None,
    };
    let status = obj.remove("status")?.as_str()?.to_owned();
    if !VALID_READ_STATUSES.contains(&status.as_str()) {
        return None;
    }
    let raw_summary = obj.remove("summary")?.as_str()?.to_owned();
    let units: Vec<u16> = raw_summary.encode_utf16().collect();
    let cleaned_units = operations::report_summary(&units, false)?;
    let summary = String::from_utf16(&cleaned_units).ok()?;
    let at = obj.remove("at")?.as_f64()?;
    if !at.is_finite() {
        return None;
    }
    let source = match obj.remove("source") {
        Some(serde_json::Value::String(s)) => Some(s),
        Some(other) => {
            obj.insert("source".to_owned(), other);
            None
        }
        None => None,
    };
    Some(SessionReport {
        status,
        summary,
        at,
        source,
        extra: obj,
    })
}

pub fn read_report(dir: &Path) -> Option<SessionReport> {
    let candidates: &[&str] = if is_conversation(dir) {
        &["session-status.json"]
    } else {
        &["report.json", "session-status.json"]
    };
    for name in candidates {
        let Ok(bytes) = fs::read(dir.join(name)) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(report) = parse_report_value(value) {
            return Some(report);
        }
    }
    None
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

pub fn write_report(
    dir: &Path,
    status: &str,
    summary: &str,
    source: Option<ReportSource>,
) -> Result<(), ReportError> {
    write_report_at(dir, status, summary, source, now_secs())
}

pub fn write_report_at(
    dir: &Path,
    status: &str,
    summary: &str,
    source: Option<ReportSource>,
    at: f64,
) -> Result<(), ReportError> {
    if !VALID_WRITE_STATUSES.contains(&status) {
        return Err(ReportError::InvalidStatus);
    }
    let units: Vec<u16> = summary.encode_utf16().collect();
    let trimmed_units =
        operations::report_summary(&units, true).ok_or(ReportError::InvalidSummary)?;
    let trimmed = String::from_utf16(&trimmed_units).map_err(|_| ReportError::InvalidSummary)?;
    store_report_at(dir, status, &trimmed, source, at)
}

pub fn store_report_at(
    dir: &Path,
    status: &str,
    summary: &str,
    source: Option<ReportSource>,
    at: f64,
) -> Result<(), ReportError> {
    let prev = read_report(dir);
    let conversation = is_conversation(dir);
    if !conversation && prev.as_ref().is_some_and(|r| is_terminal(&r.status)) {
        return Ok(());
    }
    let units: Vec<u16> = summary.encode_utf16().collect();
    let cleaned_units = operations::clean_summary(&units);
    // Keep JS trim semantics when callers pass raw strings directly to store_report_at.
    let trimmed = match operations::report_summary(&units, true) {
        Some(t) => String::from_utf16(&t).unwrap_or_default(),
        None => String::from_utf16(&cleaned_units)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    };
    let report = SessionReport {
        status: status.to_owned(),
        summary: trimmed,
        at,
        source: source.map(|s| s.as_str().to_owned()),
        extra: serde_json::Map::new(),
    };
    let bytes = serde_json::to_vec(&report)?;
    if !conversation && is_terminal(status) {
        write_exclusive_private(&dir.join("report.json"), &bytes)?;
    } else {
        atomic_replace_with(&dir.join("session-status.json"), |file| {
            file.write_all(&bytes)
        })?;
    }
    Ok(())
}

pub fn write_held_report(
    dir: &Path,
    status: &str,
    summary: &str,
    attempt: u64,
) -> Result<(), ReportError> {
    if !is_terminal(status) {
        return Ok(());
    }
    let units: Vec<u16> = summary.encode_utf16().collect();
    let trimmed = match operations::report_summary(&units, true) {
        Some(t) => String::from_utf16(&t).unwrap_or_default(),
        None => clean_summary(summary).trim().to_owned(),
    };
    let mut extra = serde_json::Map::new();
    extra.insert("attempt".to_owned(), serde_json::json!(attempt));
    let report = SessionReport {
        status: status.to_owned(),
        summary: trimmed,
        at: now_secs(),
        source: None,
        extra,
    };
    let bytes = serde_json::to_vec(&report)?;
    atomic_replace_with(&dir.join(HELD_REPORT), |file| file.write_all(&bytes))?;
    Ok(())
}

pub fn read_held_report(dir: &Path, attempt: Option<u64>) -> Option<SessionReport> {
    let bytes = fs::read(dir.join(HELD_REPORT)).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let raw_attempt = value.get("attempt").and_then(|v| v.as_f64());
    let report = parse_report_value(value)?;
    if let Some(expected) = attempt
        && raw_attempt.is_some_and(|a| a.is_finite() && a != expected as f64)
    {
        return None;
    }
    Some(report)
}

pub fn clear_held_report(dir: &Path) {
    let _ = fs::remove_file(dir.join(HELD_REPORT));
}

fn write_exclusive_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(err) => return Err(err),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)
}
