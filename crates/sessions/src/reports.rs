//! Local session report byte-contract port of `src/session/reports.ts`.
//!
//! Reads `tasks/<id>.json` directly (the same source the TypeScript CLI uses),
//! never the SQLite task store, so reports replay byte-for-byte against the TS
//! recorder. All writes are private (0600) and atomic where the source uses
//! rename-over, matching the TypeScript semantics.

use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub const REPORT_STATUSES: &[&str] = &["done", "failed", "needs-input", "running", "turn-ended"];
const HELD_REPORT: &str = "held-report.json";

/// TS `^t-\d{8}-\d{6}-[0-9a-f]{4}$` as a byte check (mirrors the store's helper).
pub fn is_task_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 22
        && b.starts_with(b"t-")
        && b[10] == b'-'
        && b[17] == b'-'
        && b[2..10].iter().all(u8::is_ascii_digit)
        && b[11..17].iter().all(u8::is_ascii_digit)
        && b[18..22]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

/// TS `validateTaskId`: a report task id is a short, safe token.
pub fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Strip control characters below 0x20 and 0x7f..0x9f, as `cleanSummary`.
pub fn clean_summary(summary: &str) -> String {
    summary
        .chars()
        .filter(|c| !((*c as u32) < 0x20 || (0x7f..=0x9f).contains(&(*c as u32))))
        .collect()
}

/// Parsed report. `summary`, `at` and `source` are validated on read; callers
/// currently decide from `status` alone.
#[allow(dead_code)]
pub(crate) struct SessionReport {
    pub(crate) status: String,
    summary: String,
    at: f64,
    source: Option<String>,
}

fn terminal(s: &str) -> bool {
    s == "done" || s == "failed"
}

/// TS `isConversation(dir)`.
fn is_conversation(dir: &Path) -> bool {
    fs::read(dir.join("interactive.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| {
            v.get("interactionMode")
                .and_then(Value::as_str)
                .map(|m| m == "conversation")
        })
        .unwrap_or(false)
}

/// TS `parseReport`.
fn parse_report(value: &Value) -> Option<SessionReport> {
    let status = value.get("status")?.as_str()?;
    if !REPORT_STATUSES.contains(&status) {
        return None;
    }
    let summary = value.get("summary")?.as_str()?;
    if summary.trim().is_empty() || summary.len() > 16000 {
        return None;
    }
    let at = value.get("at")?.as_f64()?;
    if !at.is_finite() {
        return None;
    }
    let source = value.get("source").and_then(Value::as_str).map(String::from);
    Some(SessionReport {
        status: status.to_string(),
        summary: clean_summary(summary),
        at,
        source,
    })
}

/// TS `readReport`.
pub(crate) fn read_report(dir: &Path) -> Option<SessionReport> {
    let names: &[&str] = if is_conversation(dir) {
        &["session-status.json"]
    } else {
        &["report.json", "session-status.json"]
    };
    for name in names {
        if let Ok(bytes) = fs::read(dir.join(name)) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(r) = parse_report(&v) {
                    return Some(r);
                }
            }
        }
    }
    None
}

/// TS `readHeldReport`. The CLI does not call this yet; the port keeps it so
/// held-report reads stay next to `read_report`.
#[allow(dead_code)]
pub(crate) fn read_held_report(dir: &Path, attempt: Option<i64>) -> Option<SessionReport> {
    let bytes = fs::read(dir.join(HELD_REPORT)).ok()?;
    let value = serde_json::from_slice::<Value>(&bytes).ok()?;
    let report = parse_report(&value)?;
    if let Some(attempt) = attempt {
        if let Some(v) = value.get("attempt").and_then(Value::as_f64) {
            if v.is_finite() && v.fract() == 0.0 && v as i64 != attempt {
                return None;
            }
        }
    }
    Some(report)
}

/// TS `clearHeldReport`.
pub fn clear_held_report(dir: &Path) {
    let _ = fs::remove_file(dir.join(HELD_REPORT));
}

/// TS `writeHeldReport`.
pub fn write_held_report(dir: &Path, status: &str, summary: &str, attempt: i64, now: f64) {
    if !terminal(status) {
        return;
    }
    let value = json!({
        "status": status,
        "summary": clean_summary(summary).trim(),
        "at": now,
        "attempt": attempt,
    })
    .to_string();
    pacer_foundation::fsutil::write_private(&dir.join(HELD_REPORT), value.as_bytes())
        .expect("write held report");
}

/// TS `writeReport`.
pub fn write_report(
    dir: &Path,
    status: &str,
    summary: &str,
    source: Option<&str>,
    now: f64,
) -> Result<(), String> {
    let summary = clean_summary(summary);
    if !["done", "failed", "needs-input", "running"].contains(&status) {
        return Err("report status must be done, failed, needs-input or running".into());
    }
    if summary.trim().is_empty() || summary.len() > 16000 {
        return Err("report summary must contain 1–16000 characters".into());
    }
    store_report(dir, status, &summary, source, now);
    Ok(())
}

/// TS `storeReport`.
fn store_report(dir: &Path, status: &str, summary: &str, source: Option<&str>, now: f64) {
    let prev = read_report(dir);
    let conversation = is_conversation(dir);
    if !conversation {
        if let Some(prev) = &prev {
            if terminal(&prev.status) {
                return;
            }
        }
    }
    let mut obj = serde_json::Map::new();
    obj.insert("status".into(), json!(status));
    obj.insert("summary".into(), json!(clean_summary(summary).trim()));
    obj.insert("at".into(), json!(now));
    if let Some(source) = source {
        obj.insert("source".into(), json!(source));
    }
    let value = Value::Object(obj).to_string();
    if !conversation && terminal(status) {
        // Completion has its own file so a concurrent late hook cannot overwrite it.
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Ok(mut f) = options.open(dir.join("report.json")) {
            let _ = f.write_all(value.as_bytes());
        }
    } else {
        pacer_foundation::fsutil::write_private(&dir.join("session-status.json"), value.as_bytes())
            .expect("write session status");
    }
}

/// Read the last 256KB of a file as a UTF-8 string, as `tailFile`.
fn tail_file(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(meta) => {
            let size = meta.len();
            let start = size.saturating_sub(256 * 1024) as usize;
            match fs::read(path) {
                Ok(bytes) if start <= bytes.len() => {
                    String::from_utf8_lossy(&bytes[start..]).into_owned()
                }
                _ => String::new(),
            }
        }
        Err(_) => String::new(),
    }
}

/// TS `transcriptReport`: read structured assistant text.
pub fn transcript_report(dir: &Path) -> String {
    tail_file(&dir.join("transcript-report.md"))
        .chars()
        .take(16000)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Last assistant text in a Claude or Codex JSONL transcript, as `lastAssistantText`.
fn last_assistant_text(path: &Path) -> String {
    let mut text = String::new();
    for line in tail_file(path).split('\n') {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let message = if row.get("type").and_then(Value::as_str) == Some("assistant") {
            row.get("message")
        } else if row.get("type").and_then(Value::as_str) == Some("response_item")
            && row.get("payload").and_then(|p| p.get("role")).and_then(Value::as_str)
                == Some("assistant")
        {
            row.get("payload")
        } else {
            None
        };
        if let Some(message) = message {
            if let Some(content) = message.get("content").and_then(Value::as_array) {
                let joined = content
                    .iter()
                    .filter(|c| {
                        c.get("type")
                            .and_then(Value::as_str)
                            .is_some_and(|t| t == "text" || t == "output_text")
                            && c.get("text").and_then(Value::as_str).is_some()
                    })
                    .filter_map(|c| c.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !joined.is_empty() {
                    text = joined;
                }
            }
        }
    }
    text
}

/// TS `agentHook` (`_session-hook`): apply a native hook input to a run dir.
pub fn agent_hook(dir: &Path, input: &Value, now: f64) {
    if !input.is_object() {
        return;
    }
    let h = input;
    if let Some(session_id) = h.get("session_id").and_then(Value::as_str) {
        let ok = !session_id.is_empty()
            && session_id.len() <= 128
            && session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok {
            pacer_foundation::fsutil::write_private(&dir.join("agent-session-id"), session_id.as_bytes())
                .expect("write agent session id");
        }
    }
    let mut text = h
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        if let Some(transcript) = h.get("transcript_path").and_then(Value::as_str) {
            text = last_assistant_text(&PathBuf::from(transcript));
        }
    }
    if !text.is_empty() {
        let slice = text.chars().take(16000).collect::<String>();
        pacer_foundation::fsutil::write_private(&dir.join("transcript-report.md"), slice.as_bytes())
            .expect("write transcript report");
    }
    let event = h.get("hook_event_name").and_then(Value::as_str);
    let notification_type = if event == Some("Notification") {
        h.get("notification_type")
            .map(Value::to_string)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let waiting_notification = ["permission_prompt", "idle_prompt", "elicitation_dialog"]
        .contains(&notification_type.as_str());
    let tool_name = h.get("tool_name").and_then(Value::as_str);
    let idle_at_turn_ended = notification_type == "idle_prompt"
        && read_report(dir).is_some_and(|r| r.status == "turn-ended");
    if event == Some("PermissionRequest")
        || event == Some("Elicitation")
        || (event == Some("PreToolUse")
            && matches!(tool_name, Some("AskUserQuestion") | Some("request_user_input")))
        || (waiting_notification && !idle_at_turn_ended)
    {
        let message = h
            .get("message")
            .and_then(Value::as_str)
            .filter(|m| !m.trim().is_empty())
            .map(|m| m.chars().take(16000).collect::<String>())
            .unwrap_or_else(|| "Agent is waiting for input".to_string());
        let _ = write_report(dir, "needs-input", &message, None, now);
    } else if event == Some("Stop") {
        store_report(dir, "turn-ended", "Agent finished its turn; attach to answer or report completion", None, now);
    } else if matches!(
        event,
        Some("UserPromptSubmit")
            | Some("PreToolUse")
            | Some("PostToolUse")
            | Some("PostToolUseFailure")
            | Some("ElicitationResult")
    ) {
        if event == Some("UserPromptSubmit") {
            clear_held_report(dir);
        }
        let _ = write_report(dir, "running", "Agent is working", None, now);
    }
    if let Some(event) = event {
        let status = read_report(dir).map(|r| r.status).unwrap_or_default();
        let line = json!({ "event": event, "status": status, "at": now }).to_string();
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Ok(mut f) = options.open(dir.join("events.jsonl")) {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Parse a `runs/<task-id>/<attempt>` layout, as `reportRun`.
struct ReportRun {
    dir: PathBuf,
    home: PathBuf,
    id: String,
    attempt: String,
}

fn invalid_run() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "invalid PACER_RUN_DIR layout; expected <pacerHome>/runs/<task-id>/<attempt> without symlink escapes",
    )
}

fn report_run(path: &Path) -> Result<ReportRun, std::io::Error> {
    let dir = fs::canonicalize(path)?;
    let attempt = dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(invalid_run)?
        .to_string();
    let id = dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .ok_or_else(invalid_run)?
        .to_string();
    let runs = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(invalid_run)?;
    let home = runs
        .parent()
        .ok_or_else(invalid_run)?
        .to_path_buf();
    if runs.file_name().and_then(|s| s.to_str()) != Some("runs") || !is_task_id(&id) {
        return Err(invalid_run());
    }
    let attempt_is_positive_digits = attempt.bytes().next().is_some_and(|b| b.is_ascii_digit() && b != b'0')
        && attempt.bytes().all(|b| b.is_ascii_digit());
    if !attempt_is_positive_digits {
        return Err(invalid_run());
    }
    // A whole-directory alias is allowed, but components of a supplied runs layout
    // cannot redirect a run into a different home, task or attempt (`reportRun`
    // in TypeScript: `dir === expected` when `basename(suppliedRuns) === "runs"`).
    if let Some(supplied) = std::path::absolute(path).ok() {
        if let Some(supplied_runs) = supplied.parent().and_then(|p| p.parent()) {
            if supplied_runs.file_name().and_then(|s| s.to_str()) == Some("runs") {
                if let Some(dirname) = supplied_runs.parent() {
                    let real_home = fs::canonicalize(dirname)?;
                    let expected = real_home
                        .join("runs")
                        .join(supplied.parent().and_then(|p| p.file_name()).unwrap_or_default())
                        .join(supplied.file_name().unwrap_or_default());
                    if dir != expected {
                        return Err(invalid_run());
                    }
                }
            }
        }
    }
    Ok(ReportRun {
        dir,
        home,
        id,
        attempt,
    })
}

/// Read a task record from `pacerHome/tasks/<id>.json`, as TS `readTask`.
pub fn read_task(ctx: &Ctx, id: &str) -> Option<Value> {
    let path = ctx.pacer_home.join("tasks").join(format!("{id}.json"));
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub struct ReportDestination {
    pub dir: PathBuf,
    pub source: String,
    pub attempt: i64,
    pub note: Option<String>,
}

/// TS `reportDestination`: bind agent reports to the active attempt.
pub fn report_destination(
    ctx: &Ctx,
    id: Option<&str>,
    explicit_task: bool,
) -> Result<ReportDestination, String> {
    let from_run = ctx.env.get("PACER_RUN_DIR").cloned();
    let inside_run = from_run.is_some();
    if !inside_run
        && (ctx.env.contains_key("PACER_ROLE")
            || ctx.env.contains_key("PACER_REPORT_TOKEN")
            || !explicit_task)
    {
        return Err(
            "user reports require an explicit --task from the user's own CLI; pacer report must run in the executor's launch environment for agent reports"
                .to_string(),
        );
    }
    let launch = match from_run {
        Some(p) => Some(report_run(&PathBuf::from(p)).map_err(|e| e.to_string())?),
        None => None,
    };
    let id = match id {
        Some(i) => Some(i.to_string()),
        None => launch.as_ref().map(|l| l.id.clone()),
    };
    let id = id.ok_or_else(|| "report requires --task or its launch environment".to_string())?;
    if !valid_task_id(&id) {
        return Err("invalid session task id".to_string());
    }
    if let Some(l) = &launch {
        if l.id != id {
            return Err(
                "report task id does not match PACER_RUN_DIR's task directory; use the executor's launch environment"
                    .to_string(),
            );
        }
    }
    let store = match &launch {
        Some(l) => Ctx {
            home: ctx.home.clone(),
            pacer_home: l.home.clone(),
            env: ctx.env.clone(),
            now: ctx.now,
        },
        None => ctx.clone(),
    };
    let task = read_task(&store, &id)
        .ok_or_else(|| {
            if launch.is_some() {
                format!(
                    "task {id} not found in the launch home derived from PACER_RUN_DIR; check the executor's launch environment"
                )
            } else {
                format!("task {id} not found in PACER_HOME; pacer report must run in the executor's launch environment")
            }
        })?;
    if task.get("state").and_then(Value::as_str) != Some("running") {
        let state = task.get("state").and_then(Value::as_str).unwrap_or("?");
        return Err(format!(
            "task {id} is not running (state: {state}); report only for the active attempt"
        ));
    }
    let run = task.get("run").and_then(Value::as_object).ok_or_else(|| {
        format!("task {id} has no active local run; report from its local executor")
    })?;
    if run.contains_key("host") {
        return Err(format!("task {id} has no active local run; report from its local executor"));
    }
    let dir = match run.get("dir").and_then(Value::as_str) {
        Some(d) => PathBuf::from(d),
        None => return Err(format!("task {id} has no active local run; report from its local executor")),
    };
    let dir = fs::canonicalize(&dir)
        .map_err(|_| format!("task {id} run dir is not readable"))?;
    if let Some(l) = &launch {
        let attempt_matches = run
            .get("attempt")
            .and_then(Value::as_f64)
            .is_some_and(|a| a.is_finite() && a.fract() == 0.0 && a as i64 == l.attempt.parse().unwrap_or(-1));
        if task.get("id").and_then(Value::as_str) != Some(&id)
            || l.dir != dir
            || !attempt_matches
        {
            return Err(
                "report attempt mismatch: PACER_RUN_DIR does not match the task's current attempt; use the current launch environment"
                    .to_string(),
            );
        }
    }
    let metadata: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("interactive.json")).map_err(|_| {
            format!("task {id} interactive.json is not readable")
        })?)
        .map_err(|_| format!("task {id} interactive.json is not readable"))?;
    if inside_run {
        let supplied = ctx.env.get("PACER_REPORT_TOKEN").cloned().unwrap_or_default();
        let expected = metadata
            .get("reportToken")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if supplied.is_empty()
            || expected.is_empty()
            || supplied.len() != expected.len()
            || !timing_safe_eq(supplied.as_bytes(), expected.as_bytes())
        {
            return Err(
                "PACER_REPORT_TOKEN mismatch or missing for this attempt; use the executor's launch token"
                    .to_string(),
            );
        }
    }
    let mut current_home = ctx.pacer_home.clone();
    if let Ok(real) = fs::canonicalize(&current_home) {
        current_home = real;
    }
    let note = if let Some(l) = &launch {
        if current_home != l.home {
            Some(
                "pacer: PACER_HOME was ignored for this report; using the launch home from PACER_RUN_DIR"
                    .to_string(),
            )
        } else {
            None
        }
    } else {
        None
    };
    let attempt = run
        .get("attempt")
        .and_then(Value::as_f64)
        .map(|a| a as i64)
        .unwrap_or(0);
    Ok(ReportDestination {
        dir,
        source: if inside_run { "agent" } else { "user" }.to_string(),
        attempt,
        note,
    })
}

fn timing_safe_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// TS `reportCommand`: the `pacer report` CLI verb.
pub fn report_command(args: &[String], ctx: &Ctx) -> (i32, String, String) {
    let mut id: Option<String> = None;
    let mut status = String::new();
    let mut summary = String::new();
    let mut explicit_task = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if (arg == "--status" || arg == "--outcome") && i + 1 < args.len() {
            i += 1;
            status = args[i].clone();
        } else if arg == "--summary" && i + 1 < args.len() {
            i += 1;
            summary = args[i].clone();
        } else if arg == "--task" && i + 1 < args.len() && id.is_none() {
            i += 1;
            id = Some(args[i].clone());
            explicit_task = true;
        } else if !arg.starts_with('-') && id.is_none() {
            id = Some(arg.clone());
        } else {
            return (
                2,
                String::new(),
                "usage: pacer report [task-id] --status done|failed|needs-input|running --summary <text>"
                    .to_string(),
            );
        }
        i += 1;
    }
    // Match TS `reportCommand`: destination is resolved first; an empty or
    // unknown status fails inside `write_report` with the status vocabulary.
    match report_destination(ctx, id.as_deref(), explicit_task) {
        Ok(dest) => match write_report(&dest.dir, &status, &summary, Some(&dest.source), ctx.now)
        {
            Ok(()) => {
                if status == "done" || status == "failed" {
                    let _ = write_held_report(&dest.dir, &status, &summary, dest.attempt, ctx.now);
                }
                (
                    0,
                    format!("Reported {status}"),
                    dest.note.unwrap_or_default(),
                )
            }
            Err(e) => (2, String::new(), format!("pacer: {e}")),
        },
        Err(e) => (2, String::new(), format!("pacer: {e}")),
    }
}

#[cfg(test)]
mod tests;