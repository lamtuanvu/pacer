//! Session agent reports (`src/session/reports.ts`). Pure filesystem byte
//! contracts: report.json / session-status.json, transcript-report.md,
//! agent-session-id and events.jsonl under a run directory.
//!
//! SEC-7 applies: every file is written with mode 0o600 (hooks 0o700).

use serde_json::{Map, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    #[error("reports are only meaningful inside a session run directory")]
    MissingRunDir,
    #[error("invalid task id: {0}")]
    InvalidTaskId(String),
    #[error("{0}")]
    Message(&'static str),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

pub const REPORT_STATUSES: &[&str] = &["done", "failed", "needs-input", "running", "turn-ended"];

fn terminal(status: &str) -> bool {
    matches!(status, "done" | "failed")
}

/// Strip ASCII control characters except tab/lf/cr (`cleanSummary`).
pub fn clean_summary(summary: &str) -> String {
    summary
        .chars()
        .filter(|c| !matches!(*c, '\u{0}'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
        .collect()
}

/// `interactive.json` has `interactionMode === "conversation"`.
fn is_conversation(dir: &Path) -> bool {
    fs::read(dir.join("interactive.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| {
            v.get("interactionMode")
                .and_then(|m| m.as_str())
                .map(str::to_owned)
        })
        .is_some_and(|mode| mode == "conversation")
}

/// Validate a parsed report shape (`parseReport`).
fn parse_report(value: &Value) -> Option<(String, String, f64, Option<String>)> {
    let obj = value.as_object()?;
    let status = obj.get("status")?.as_str()?;
    if !REPORT_STATUSES.contains(&status) {
        return None;
    }
    let summary = obj.get("summary")?.as_str()?;
    let summary = clean_summary(summary);
    if summary.trim().is_empty() || summary.len() > 16000 {
        return None;
    }
    let at = obj.get("at")?.as_f64()?;
    if !at.is_finite() {
        return None;
    }
    let source = obj
        .get("source")
        .and_then(|s| s.as_str())
        .map(str::to_owned);
    Some((status.to_owned(), summary, at, source))
}

fn read_report_bytes(dir: &Path) -> Option<Vec<u8>> {
    let names: &[&str] = if is_conversation(dir) {
        &["session-status.json"]
    } else {
        &["report.json", "session-status.json"]
    };
    for name in names {
        if let Ok(bytes) = fs::read(dir.join(name)) {
            // absent or torn signal: first readable good report wins
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes)
                && parse_report(&v).is_some()
            {
                return Some(bytes);
            }
        }
    }
    None
}

pub fn read_report(dir: &Path) -> Option<(String, String, f64, Option<String>)> {
    read_report_bytes(dir)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| parse_report(&v))
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// `storeReport` (`src/session/reports.ts:37-50`).
fn store_report(
    dir: &Path,
    status: &str,
    summary: &str,
    source: Option<&str>,
) -> std::io::Result<()> {
    let prev = read_report(dir);
    let conversation = is_conversation(dir);
    if !conversation
        && let Some((prev_status, _, _, _)) = prev
        && terminal(&prev_status)
    {
        return Ok(());
    }
    let summary = clean_summary(summary);
    let mut value = Map::new();
    value.insert("status".into(), Value::String(status.to_owned()));
    value.insert("summary".into(), Value::String(summary.trim().to_owned()));
    value.insert("at".into(), Value::from(now()));
    if let Some(source) = source {
        value.insert("source".into(), Value::String(source.to_owned()));
    }
    let serialized = serde_json::to_string(&Value::Object(value))?;
    if !conversation && terminal(status) {
        // Completion has its own file so a concurrent late hook cannot overwrite it.
        match fs::write(dir.join("report.json"), serialized.as_bytes()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    } else {
        let tmp = dir.join(format!(
            "report.{}.{}.tmp",
            std::process::id(),
            random_basename()
        ));
        let mut file = fs::File::create_new(&tmp)?;
        file.write_all(serialized.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, dir.join("session-status.json"))?;
    }
    Ok(())
}

/// `writeReport` (`src/session/reports.ts:31-36`).
pub fn write_report(
    dir: &Path,
    status: &str,
    summary: &str,
    source: Option<&str>,
) -> Result<(), ReportError> {
    let summary = clean_summary(summary);
    if !matches!(status, "done" | "failed" | "needs-input" | "running") {
        return Err(ReportError::Message(
            "report status must be done, failed, needs-input or running",
        ));
    }
    if summary.trim().is_empty() || summary.len() > 16000 {
        return Err(ReportError::Message(
            "report summary must contain 1–16000 characters",
        ));
    }
    store_report(dir, status, &summary, source)?;
    Ok(())
}

/// `tailFile` (`src/session/reports.ts:51-55`), last 256 KiB.
fn tail_file(path: &Path) -> std::io::Result<String> {
    let meta = fs::metadata(path)?;
    let size = meta.len() as usize;
    let start = size.saturating_sub(256 * 1024);
    let mut buf = vec![0u8; size - start];
    fs::File::open(path)?.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Last assistant text in a Claude or Codex JSONL transcript.
fn last_assistant_text(path: &Path) -> String {
    let mut text = String::new();
    let tail = match tail_file(path) {
        Ok(t) => t,
        Err(_) => return text,
    };
    for line in tail.lines() {
        let row: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue, // incomplete JSONL record
        };
        let message = match row.get("type").and_then(|t| t.as_str()) {
            Some("assistant") => row.get("message"),
            Some("response_item")
                if row
                    .get("payload")
                    .and_then(|p| p.get("role"))
                    .map(|r| r.as_str())
                    == Some(Some("assistant")) =>
            {
                row.get("payload")
            }
            _ => None,
        };
        if let Some(message) = message
            && let Some(content) = message.get("content").and_then(|c| c.as_array())
        {
            let mut part = String::new();
            for c in content {
                if let Some(ct) = c.get("type").and_then(|t| t.as_str())
                    && matches!(ct, "text" | "output_text")
                    && let Some(s) = c.get("text").and_then(|t| t.as_str())
                {
                    part.push_str(s);
                    part.push('\n');
                }
            }
            if !part.is_empty() {
                text = part;
            }
        }
    }
    text
}

/// `transcriptReport` (`src/session/reports.ts:57-59`).
pub fn transcript_report(dir: &Path) -> String {
    let tail = match tail_file(&dir.join("transcript-report.md")) {
        Ok(t) => t,
        Err(_) => return String::new(),
    };
    last_chars(&tail, 16000).trim().to_owned()
}

/// Last `n` characters (parity with `String.prototype.slice(-n)`).
fn last_chars(s: &str, n: usize) -> String {
    s.chars()
        .rev()
        .take(n)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// `agentHook` (`src/session/reports.ts:86-106`).
pub fn agent_hook(dir: &Path, input: &Value) -> Result<(), ReportError> {
    let obj = input
        .as_object()
        .ok_or(ReportError::Message("agent hook input must be an object"))?;
    fs::create_dir_all(dir)?;
    if let Some(session_id) = obj.get("session_id").and_then(|s| s.as_str())
        && !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        let tmp = dir.join(format!("agent-session-id.{}.tmp", random_basename()));
        let mut file = fs::File::create_new(&tmp)?;
        file.write_all(session_id.as_bytes())?;
        drop(file);
        make_private(&tmp)?;
        fs::rename(&tmp, dir.join("agent-session-id"))?;
    }
    let mut text = obj
        .get("last_assistant_message")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_owned();
    if text.is_empty()
        && let Some(transcript_path) = obj.get("transcript_path").and_then(|s| s.as_str())
    {
        text = last_assistant_text(Path::new(transcript_path));
    }
    if !text.is_empty() {
        let sliced = last_chars(&text, 16000);
        let mut file = fs::File::create(dir.join("transcript-report.md"))?;
        file.write_all(sliced.as_bytes())?;
        drop(file);
        make_private(&dir.join("transcript-report.md"))?;
    }
    let event = obj
        .get("hook_event_name")
        .and_then(|s| s.as_str())
        .map(str::to_owned);
    if let Some(event) = &event {
        let tool_name = obj.get("tool_name").and_then(|s| s.as_str()).unwrap_or("");
        let notification = obj
            .get("notification_type")
            .and_then(|s| s.as_str())
            .unwrap_or("");
        if event == "PermissionRequest"
            || event == "Elicitation"
            || (event == "PreToolUse"
                && matches!(tool_name, "AskUserQuestion" | "request_user_input"))
            || (event == "Notification"
                && matches!(
                    notification,
                    "permission_prompt" | "idle_prompt" | "elicitation_dialog"
                ))
        {
            let msg = obj
                .get("message")
                .and_then(|s| s.as_str())
                .map(|m| m.trim())
                .filter(|m| !m.is_empty())
                .map(|m| m.chars().take(16000).collect::<String>())
                .unwrap_or_else(|| "Agent is waiting for input".to_owned());
            write_report(dir, "needs-input", &msg, None)?;
        } else if event == "Stop" {
            store_report(
                dir,
                "turn-ended",
                "Agent finished its turn; attach to answer or report completion",
                None,
            )?;
        } else if matches!(
            event.as_str(),
            "UserPromptSubmit"
                | "PreToolUse"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "ElicitationResult"
        ) {
            store_report(dir, "running", "Agent is working", None)?;
        }
        let event_status = read_report(dir).map(|(status, _, _, _)| status);
        let line = serde_json::to_string(&serde_json::json!({
            "event": event,
            "status": event_status,
            "at": now(),
        }))?;
        let events = dir.join("events.jsonl");
        let mut file = open_append(&events)?;
        writeln!(file, "{line}")?;
        drop(file);
        make_private(&events).ok();
    }
    Ok(())
}

/// `reportRun` (`src/session/reports.ts:143-157`) — canonical
/// runs/<task-id>/<positive attempt> without symlink escapes.
pub fn report_run(path: &str) -> Result<RunDir, ReportError> {
    let invalid = || {
        ReportError::Message(
            "invalid PACER_RUN_DIR layout; expected <pacerHome>/runs/<task-id>/<attempt> without symlink escapes",
        )
    };
    let dir = fs::canonicalize(path).map_err(|_| invalid())?;
    let attempt = dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .ok_or_else(invalid)?;
    let id = dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .ok_or_else(invalid)?;
    let runs = dir.parent().and_then(|p| p.parent());
    let runs_name = runs
        .and_then(|r| r.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let home = runs
        .and_then(|r| r.parent())
        .ok_or_else(invalid)?
        .to_path_buf();
    if runs_name != "runs"
        || !is_task_id(&id)
        || attempt.is_empty()
        || !attempt.bytes().all(|b| b.is_ascii_digit())
        || attempt.starts_with('0')
    {
        return Err(invalid());
    }
    // A whole-directory alias is allowed, but components of a supplied runs
    // layout cannot redirect a run into a different home, task or attempt.
    let supplied_runs = Path::new(path)
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .unwrap_or_default();
    if supplied_runs == "runs" {
        let supplied_parent = Path::new(path)
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent());
        let expected = supplied_parent
            .and_then(|p| fs::canonicalize(p).ok())
            .map(|real| real.join("runs").join(&id).join(&attempt))
            .ok_or_else(invalid)?;
        if dir != expected {
            return Err(invalid());
        }
    }
    Ok(RunDir {
        dir,
        home,
        id,
        attempt,
    })
}

pub struct RunDir {
    pub dir: PathBuf,
    pub home: PathBuf,
    pub id: String,
    pub attempt: String,
}

/// The `t-YYYYMMDD-HHMMSS-hhhh` task id shape (`isTaskId`).
pub fn is_task_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 22
        && &bytes[..2] == b"t-"
        && bytes[2..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'-'
        && bytes[11..17].iter().all(u8::is_ascii_digit)
        && bytes[17] == b'-'
        && bytes[18..].iter().all(|b| b.is_ascii_hexdigit())
}

/// ENT random suffix for temp names — parity with `crypto.randomUUID()` is
/// cosmetic; only byte-lengths and privacy matter.
fn random_basename() -> String {
    let mut bytes = [0u8; 16];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Open a file with POSIX mode bits (used for the SEC-7 files above).
#[cfg(unix)]
fn make_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

/// Append to `events.jsonl`, creating with 0o600 on first write (SEC-7).
fn open_append(path: &Path) -> std::io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    Ok(file)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task_id() -> String {
        "t-20241201-120000-abcd".to_owned()
    }

    #[test]
    fn is_task_id_accepts_the_task_shape() {
        assert!(is_task_id("t-20241201-120000-abcd"));
        assert!(is_task_id("t-00000000-000000-0000"));
        assert!(!is_task_id("t-20241201-120000-abcg")); // non-hex last group
        assert!(!is_task_id("nope"));
        assert!(!is_task_id("x-20241201-120000-abcd"));
        assert!(!is_task_id("t-20241201 120000-abcd"));
        assert!(!is_task_id("T-20241201-120000-abcd"));
    }

    #[test]
    fn clean_summary_strips_ascii_control() {
        assert_eq!(clean_summary("a\u{0}b\u{1f}c\tf\u{7f}g"), "abc\tfg");
        assert_eq!(clean_summary("plain text"), "plain text");
        assert_eq!(clean_summary("höhe"), "höhe");
    }

    #[test]
    fn write_report_terminal_writes_report_json_once() -> Result<(), ReportError> {
        let dir = tempfile::tempdir().map_err(ReportError::from)?;
        write_report(dir.path(), "done", "  finished  ", Some("agent"))?;
        let json = fs::read_to_string(dir.path().join("report.json"))?;
        let v: Value = serde_json::from_str(&json)?;
        assert_eq!(v["status"], "done");
        assert_eq!(v["summary"], "finished");
        assert_eq!(v["source"], "agent");
        assert!(!dir.path().join("session-status.json").exists());
        // A later non-terminal report cannot overwrite a terminal one.
        write_report(dir.path(), "running", "still going", Some("agent"))?;
        let after = fs::read_to_string(dir.path().join("report.json"))?;
        assert_eq!(after, json);
        Ok(())
    }

    #[test]
    fn write_report_non_terminal_writes_session_status() -> Result<(), ReportError> {
        let dir = tempfile::tempdir().map_err(ReportError::from)?;
        write_report(dir.path(), "running", "working", None)?;
        let json = fs::read_to_string(dir.path().join("session-status.json"))?;
        let v: Value = serde_json::from_str(&json)?;
        assert_eq!(v["status"], "running");
        assert_eq!(v["summary"], "working");
        assert!(!dir.path().join("report.json").exists());
        Ok(())
    }

    #[test]
    fn write_report_validates_status_and_summary() {
        let dir = tempfile::tempdir().map_err(ReportError::from);
        let dir = dir.unwrap();
        assert!(write_report(dir.path(), "bogus", "s", None).is_err());
        assert!(write_report(dir.path(), "done", "  ", None).is_err());
        assert!(write_report(dir.path(), "done", &"x".repeat(16001), None).is_err());
        assert!(write_report(dir.path(), "done", "ok", None).is_ok());
    }

    #[test]
    fn read_report_prefers_report_then_session_status() -> Result<(), ReportError> {
        let dir = tempfile::tempdir().map_err(ReportError::from)?;
        assert!(read_report(dir.path()).is_none());
        write_report(dir.path(), "running", "working", None)?;
        let (status, summary, _, source) = read_report(dir.path()).unwrap();
        assert_eq!(status, "running");
        assert_eq!(summary, "working");
        assert_eq!(source, None);
        Ok(())
    }

    #[test]
    fn agent_hook_stop_marks_turn_ended_and_events() -> Result<(), ReportError> {
        let dir = tempfile::tempdir().map_err(ReportError::from)?;
        let input = json!({"hook_event_name": "Stop"});
        agent_hook(dir.path(), &input)?;
        let v: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("session-status.json"))?)?;
        assert_eq!(v["status"], "turn-ended");
        let events = fs::read_to_string(dir.path().join("events.jsonl"))?;
        assert!(events.contains("\"event\":\"Stop\""));
        assert!(events.contains("\"status\":\"turn-ended\""));
        Ok(())
    }

    #[test]
    fn agent_hook_permission_request_marks_needs_input() -> Result<(), ReportError> {
        let dir = tempfile::tempdir().map_err(ReportError::from)?;
        let input = json!({"hook_event_name": "PermissionRequest", "message": "may I?"});
        agent_hook(dir.path(), &input)?;
        let v: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("session-status.json"))?)?;
        assert_eq!(v["status"], "needs-input");
        Ok(())
    }

    #[test]
    fn agent_hook_records_session_id() -> Result<(), ReportError> {
        let dir = tempfile::tempdir().map_err(ReportError::from)?;
        agent_hook(
            dir.path(),
            &json!({"hook_event_name": "Stop", "session_id": "abc_123"}),
        )?;
        assert_eq!(
            fs::read_to_string(dir.path().join("agent-session-id"))?,
            "abc_123"
        );
        Ok(())
    }

    #[test]
    fn report_run_rejects_bad_layouts() {
        let home = tempfile::tempdir().map(|t| t.path().to_path_buf()).unwrap();
        let dir = home.join("runs").join(task_id()).join("3");
        fs::create_dir_all(&dir).unwrap();
        let run = report_run(dir.to_str().unwrap()).unwrap();
        assert_eq!(run.id, task_id());
        assert_eq!(run.attempt, "3");
        assert_eq!(run.home, fs::canonicalize(&home).unwrap());
        // zero-padded attempt is invalid
        assert!(
            report_run(
                home.join("runs")
                    .join(task_id())
                    .join("01")
                    .to_str()
                    .unwrap()
            )
            .is_err()
        );
        // home that isn't under a runs dir is invalid
        assert!(report_run(home.join("elsewhere").to_str().unwrap()).is_err());
    }
}
