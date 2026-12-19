//! Native `_session-hook` command handler (`src/cli.ts:933-940`, `src/session/reports.ts:86-232`).
use pacer_sessions::{
    files::atomic_replace_with,
    reports::{clear_held_report, read_report, store_report_at, write_report},
};
use pacer_store::{TaskStore, is_task_id};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const TAIL_BYTES: usize = 256 * 1024;
const MAX_REPORT_CHARS: usize = 16_000;

pub fn run_blocking(dir_arg: &str, env: &HashMap<String, String>) -> i32 {
    let result = session_hook_with_reader(Path::new(dir_arg), env, || {
        let mut buf = Vec::new();
        io::stdin().read_to_end(&mut buf)?;
        Ok(buf)
    });
    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("{err}");
            2
        }
    }
}

pub fn session_hook(
    dir: &Path,
    stdin_bytes: &[u8],
    env: &HashMap<String, String>,
) -> Result<(), String> {
    session_hook_with_reader(dir, env, || Ok(stdin_bytes.to_vec()))
}

pub fn session_hook_with_reader<F>(
    dir: &Path,
    env: &HashMap<String, String>,
    read_stdin: F,
) -> Result<(), String>
where
    F: FnOnce() -> io::Result<Vec<u8>>,
{
    let verified_dir = verify_hook_destination(dir, env)?;
    let bytes = read_stdin().map_err(|err| format!("failed to read hook payload: {err}"))?;
    let input: Value = serde_json::from_slice(&bytes)
        .map_err(|err| format!("invalid hook JSON payload: {err}"))?;
    agent_hook(&verified_dir, &input);
    Ok(())
}

pub fn verify_hook_destination(
    dir_arg: &Path,
    env: &HashMap<String, String>,
) -> Result<PathBuf, String> {
    let Some(from_run) = env.get("PACER_RUN_DIR") else {
        return Err("user reports require an explicit --task from the user's own CLI; pacer report must run in the executor's launch environment for agent reports".into());
    };
    let launch = report_run(from_run)?;
    if !launch.home.join("state/tasks.db").exists() && !launch.home.join("tasks").is_dir() {
        return Err(format!(
            "task {} not found in the launch home derived from PACER_RUN_DIR; check the executor's launch environment",
            launch.id
        ));
    }
    let mut store = TaskStore::open(&launch.home).map_err(|err| err.to_string())?;
    let Some(task) = store.read(&launch.id).map_err(|err| err.to_string())? else {
        return Err(format!(
            "task {} not found in the launch home derived from PACER_RUN_DIR; check the executor's launch environment",
            launch.id
        ));
    };
    let state = task.get("state").and_then(Value::as_str).unwrap_or("");
    if state != "running" {
        return Err(format!(
            "task {} is not running (state: {state}); report only for the active attempt",
            launch.id
        ));
    }
    let run = task.get("run").and_then(Value::as_object);
    let has_remote_host = run.and_then(|r| r.get("host")).is_some_and(js_truthy);
    let Some(run) = run.filter(|_| !has_remote_host) else {
        return Err(format!(
            "task {} has no active local run; report from its local executor",
            launch.id
        ));
    };
    let Some(run_dir_raw) = run.get("dir").and_then(Value::as_str) else {
        return Err(format!(
            "task {} has no active local run; report from its local executor",
            launch.id
        ));
    };
    let run_dir = fs::canonicalize(run_dir_raw).map_err(|_| {
        format!(
            "task {} has no active local run; report from its local executor",
            launch.id
        )
    })?;
    let task_id_matches = task.get("id").and_then(Value::as_str) == Some(launch.id.as_str());
    let attempt_matches = run
        .get("attempt")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
        .is_some_and(|a| a.to_string() == launch.attempt);
    if !task_id_matches || run_dir != launch.dir || !attempt_matches {
        return Err("report attempt mismatch: PACER_RUN_DIR does not match the task's current attempt; use the current launch environment".into());
    }

    let meta_bytes = fs::read(run_dir.join("interactive.json"))
        .map_err(|err| format!("failed to read interactive.json: {err}"))?;
    let meta: Value = serde_json::from_slice(&meta_bytes)
        .map_err(|err| format!("invalid interactive.json: {err}"))?;
    let expected = meta
        .get("reportToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    let supplied = env
        .get("PACER_REPORT_TOKEN")
        .map(String::as_str)
        .unwrap_or("");
    let conversation_status = task["interactionMode"] == "conversation"
        && meta["interactionMode"] == "conversation"
        && meta.get("reportToken").is_none();
    if !conversation_status && !constant_time_nonempty_eq(supplied.as_bytes(), expected.as_bytes())
    {
        return Err("PACER_REPORT_TOKEN mismatch or missing for this attempt; use the executor's launch token".into());
    }

    let Ok(dest) = fs::canonicalize(dir_arg) else {
        return Err("invalid hook destination".into());
    };
    if dest != run_dir {
        return Err("invalid hook destination".into());
    }
    Ok(dest)
}

pub(crate) struct ReportRun {
    pub(crate) dir: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) id: String,
    pub(crate) attempt: String,
}

pub(crate) fn report_run(path: &str) -> Result<ReportRun, String> {
    let invalid = || {
        "invalid PACER_RUN_DIR layout; expected <pacerHome>/runs/<task-id>/<attempt> without symlink escapes".to_owned()
    };
    let dir = fs::canonicalize(path).map_err(|_| invalid())?;
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let attempt = attempt_of_run_dir(name);
    let id_dir = dir.parent().ok_or_else(invalid)?;
    let id = id_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let runs_dir = id_dir.parent().ok_or_else(invalid)?;
    let runs_name = runs_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let home = runs_dir.parent().ok_or_else(invalid)?;

    if runs_name != "runs" || !is_task_id(id) || attempt.is_none() {
        return Err(invalid());
    }

    let supplied = resolve_lexical(Path::new(path));
    if let (Some(sup_attempt), Some(sup_id_dir)) = (supplied.file_name(), supplied.parent())
        && let Some(sup_id) = sup_id_dir.file_name()
        && let Some(sup_runs) = sup_id_dir.parent()
        && sup_runs.file_name().and_then(|n| n.to_str()) == Some("runs")
        && let Some(sup_home) = sup_runs.parent()
    {
        let real_home = fs::canonicalize(sup_home).map_err(|_| invalid())?;
        let expected = real_home.join("runs").join(sup_id).join(sup_attempt);
        if dir != expected {
            return Err(invalid());
        }
    }

    Ok(ReportRun {
        dir: dir.clone(),
        home: home.to_path_buf(),
        id: id.to_owned(),
        attempt: attempt.unwrap_or_default().to_owned(),
    })
}

/// The attempt a run folder belongs to: `<attempt>`, or `<attempt>-resume<n>` for a run resumed after a
/// pause for an update, which keeps its attempt number (`^([1-9][0-9]*)(?:-resume[1-9][0-9]*)?$`).
fn attempt_of_run_dir(name: &str) -> Option<&str> {
    let counted = |text: &str| {
        !text.is_empty() && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit())
    };
    let (attempt, resume) = match name.split_once("-resume") {
        Some((attempt, resume)) => (attempt, Some(resume)),
        None => (name, None),
    };
    (counted(attempt) && resume.is_none_or(counted)).then_some(attempt)
}

#[cfg(test)]
mod run_dir_tests {
    use super::attempt_of_run_dir;

    #[test]
    fn a_resumed_run_folder_keeps_its_attempt() {
        assert_eq!(attempt_of_run_dir("3"), Some("3"));
        assert_eq!(attempt_of_run_dir("12-resume2"), Some("12"));
        for bad in [
            "",
            "0",
            "03",
            "1-resume",
            "1-resume0",
            "1-resume01",
            "1-resumex",
            "-resume1",
            "1-resume1-resume1",
            "a",
        ] {
            assert_eq!(attempt_of_run_dir(bad), None, "{bad:?}");
        }
    }
}

fn resolve_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn agent_hook(dir: &Path, input: &Value) {
    let Some(obj) = input.as_object() else {
        return;
    };
    if let Some(session_id) = obj.get("session_id").and_then(Value::as_str)
        && valid_session_id(session_id)
    {
        let _ = atomic_replace_with(&dir.join("agent-session-id"), |f| {
            f.write_all(session_id.as_bytes())
        });
    }

    let mut text = obj
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if text.is_empty()
        && let Some(path) = obj.get("transcript_path").and_then(Value::as_str)
    {
        text = last_assistant_text(Path::new(path));
    }
    if !text.is_empty() {
        let trimmed = tail_chars(&text, MAX_REPORT_CHARS);
        let _ = atomic_replace_with(&dir.join("transcript-report.md"), |f| {
            f.write_all(trimmed.as_bytes())
        });
    }

    let event = obj.get("hook_event_name").and_then(Value::as_str);
    let notification_type = if event == Some("Notification") {
        obj.get("notification_type")
            .and_then(Value::as_str)
            .unwrap_or("")
    } else {
        ""
    };
    let tool_name = obj.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let waiting_notification = matches!(
        notification_type,
        "permission_prompt" | "idle_prompt" | "elicitation_dialog"
    );
    let idle_at_turn_ended = notification_type == "idle_prompt"
        && read_report(dir).is_some_and(|r| r.status == "turn-ended");

    if event == Some("PermissionRequest")
        || event == Some("Elicitation")
        || (event == Some("PreToolUse")
            && matches!(tool_name, "AskUserQuestion" | "request_user_input"))
        || (waiting_notification && !idle_at_turn_ended)
    {
        let msg = obj
            .get("message")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|s| head_chars(s, MAX_REPORT_CHARS))
            .unwrap_or_else(|| "Agent is waiting for input".to_owned());
        let _ = write_report(dir, "needs-input", &msg, None);
    } else if event == Some("Stop") {
        let _ = store_report_at(
            dir,
            "turn-ended",
            "Agent finished its turn; attach to answer or report completion",
            None,
            now_secs(),
        );
    } else if matches!(
        event,
        Some(
            "UserPromptSubmit"
                | "PreToolUse"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "ElicitationResult"
        )
    ) {
        if event == Some("UserPromptSubmit") {
            clear_held_report(dir);
        }
        let _ = write_report(dir, "running", "Agent is working", None);
    }

    if let Some(event_name) = event {
        let status = read_report(dir).map(|r| r.status);
        let entry = match status {
            Some(status) => json!({ "event": event_name, "status": status, "at": now_secs() }),
            None => json!({ "event": event_name, "at": now_secs() }),
        };
        let mut line = entry.to_string();
        line.push('\n');
        let _ = append_private(&dir.join("events.jsonl"), line.as_bytes());
    }
}

fn last_assistant_text(path: &Path) -> String {
    let Ok(text) = tail_file(path) else {
        return String::new();
    };
    let mut latest = String::new();
    for line in text.split('\n') {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let message = match row.get("type").and_then(Value::as_str) {
            Some("assistant") => row.get("message"),
            Some("response_item") => row
                .get("payload")
                .filter(|p| p.get("role").and_then(Value::as_str) == Some("assistant")),
            _ => None,
        };
        let Some(items) = message
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        let parts: Vec<&str> = items
            .iter()
            .filter(|c| {
                matches!(
                    c.get("type").and_then(Value::as_str),
                    Some("text" | "output_text")
                )
            })
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect();
        if !parts.is_empty() {
            latest = parts.join("\n");
        }
    }
    latest
}

/// `transcriptReport`: the last 16,000 UTF-16 units of the structured assistant text the hooks
/// kept for this run, trimmed; empty when there is none.
pub fn transcript_report(dir: &Path) -> String {
    let Ok(text) = tail_file(&dir.join("transcript-report.md")) else {
        return String::new();
    };
    let mut units = 0;
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| {
            units += c.len_utf16();
            units <= 16_000
        })
        .last()
        .map_or(text.len(), |(i, _)| i);
    text[start..].trim().to_owned()
}

/// Read the last `TAIL_BYTES` of a regular file, like `tailFile` in `src/session/reports.ts`.
/// Non-regular paths (devices, FIFOs, sockets) are refused: `/dev/zero` reports size 0 and
/// never reaches EOF, so an unbounded read would hang or exhaust memory.
fn tail_file(path: &Path) -> io::Result<String> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let size = file.metadata()?.len();
    let start = size.saturating_sub(TAIL_BYTES as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((size - start) as usize);
    file.take(TAIL_BYTES as u64).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn tail_chars(s: &str, max_chars: usize) -> &str {
    let mut count = 0usize;
    for (idx, _) in s.char_indices().rev() {
        count += 1;
        if count == max_chars {
            return &s[idx..];
        }
    }
    s
}

fn head_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub(crate) fn constant_time_nonempty_eq(a: &[u8], b: &[u8]) -> bool {
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

pub(crate) fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) => true,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn append_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn tail_file_reads_only_the_last_tail_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let mut body = vec![b'a'; 1024 * 1024];
        body.extend_from_slice(b"END");
        fs::write(&path, &body).unwrap();

        let tail = tail_file(&path).unwrap();
        assert_eq!(tail.len(), TAIL_BYTES);
        assert!(tail.ends_with("END"));
    }

    #[test]
    fn tail_file_refuses_non_regular_paths_without_blocking() {
        // /dev/zero reports size 0 and never reaches EOF; a regression would hang here.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(tail_file(Path::new("/dev/zero")).is_err());
        });
        let refused = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("tail_file hung on /dev/zero");
        assert!(refused, "/dev/zero must be refused, not read");
    }
}
