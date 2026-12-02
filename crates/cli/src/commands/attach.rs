//! Native `attach` and `takeover` (`src/session/attach.ts`). A viewer opens a
//! session's PTY over its Unix control socket (or replays the recording) and
//! streams input through the shared `AttachKeys` keyboard model.
//!
//! Executors open read-only (API-5); the host decides control from the first
//! control frame.

use super::Env;
use crate::output::CmdResult;
use pacer_sessions::attach::{Action, AttachKeys};
use pacer_sessions::framing::{Frame, WireDecoder, wire};
use pacer_sessions::recording::read_recording;
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::fmt::Write as _;

// Frame kinds shared with the session wire (see `framing` upstream).
const FRAME_SNAPSHOT: u8 = 2;
const FRAME_OUTPUT: u8 = 1;
const FRAME_EXIT: u8 = 4;
const FRAME_HELLO: u8 = 6;

/// Resolve the session directory under `pacerHome/runs/<id>`, as
/// `attachDirectory`. `attempt` selects a replay attempt (default: latest).
fn attach_directory(env: &Env, id: &str, attempt: Option<u64>) -> Result<PathBuf, String> {
    let home = env
        .get("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let root = home.join("runs").join(id);
    if !root.is_dir() {
        return Err(format!("unknown task {id}"));
    }
    let n = match attempt.or_else(|| {
        std::fs::read_dir(&root)
            .ok()
            .and_then(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter_map(|e| e.file_name().to_string_lossy().parse::<u64>().ok())
                    .max()
            })
    }) {
        Some(n) if n >= 1 => n,
        _ => return Err("invalid session attempt".into()),
    };
    let dir = root.join(n.to_string());
    if !dir.join("session.log").exists() && !dir.join("session.ckpt").exists() {
        return Err("This attempt has no PTY recording (enable execution.session: pty)".into());
    }
    Ok(dir)
}

fn read_only_from(env: &Env) -> bool {
    env.get("PACER_ROLE")
        .is_some_and(|role| role == "executor")
}

/// Render a protocol frame; `true` means the viewer should detach.
fn render_frame(frame: &Frame, out: &mut String, err: &mut String) -> bool {
    match frame.kind {
        FRAME_SNAPSHOT => {
            let _: Value = serde_json::from_slice(&frame.data).unwrap_or_else(|_| Value::Null);
            let _ = write!(out, "\x1b[0m\x1b[2J\x1b[H");
            let _ = out.push_str(&String::from_utf8_lossy(&frame.data));
        }
        FRAME_OUTPUT => {
            let text = String::from_utf8_lossy(&frame.data);
            let _ = out.push_str(&text);
        }
        FRAME_EXIT => {
            let _: Value = serde_json::from_slice(&frame.data).unwrap_or_else(|_| Value::Null);
            let _ = err.push_str("session ended\n");
            return true;
        }
        _ => {}
    }
    false
}

/// Open the live socket (or replay the recording) and stream until detach.
fn run_viewer(
    dir: &Path,
    env: &Env,
    takeover: bool,
    control: bool,
    label: &str,
    mut stdin: StdInFeed,
) -> Result<(), String> {
    let read_only = read_only_from(env);
    let mut keys = AttachKeys::new(takeover);
    let mut decoded = WireDecoder::default();
    let mut out = String::new();
    let mut err = String::new();

    // Live attach unless the host has exited.
    let live = (!dir.join("exit").exists())
        .then(|| UnixStream::connect(dir.join("session.sock")))
        .and_then(|r| r.ok());
    if let Some(mut sock) = live {
        let hello = format!(
            "{}",
            serde_json::json!({
                "v": 1, "client": "cli", "label": label,
                "cols": 120, "rows": 40,
                "readOnly": read_only
            })
        );
        let hello_frame = wire(FRAME_HELLO, hello.as_bytes()).map_err(|e| e.to_string())?;
        sock.write_all(&hello_frame).map_err(|e| e.to_string())?;

        let mut buf = vec![0u8; 4096];
        loop {
            let n = sock.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            for frame in decoded.push(&buf[..n]).map_err(|e| e.to_string())? {
                if render_frame(&frame, &mut out, &mut err) {
                    write_stdout(&out, &err, control);
                    return Ok(());
                }
            }
            // Feed pending user input (non-interactive: line-buffered via stdin feed).
            let mut actions = Vec::new();
            for chunk in stdin.take() {
                if keys.push(&chunk, &mut actions) {
                    write_stdout(&out, &err, control);
                    return Ok(());
                }
            }
            for action in actions {
                match action {
                    Action::Frame(kind, bytes) => {
                        let frame = wire(kind, &bytes).map_err(|e| e.to_string())?;
                        sock.write_all(&frame).map_err(|e| e.to_string())?;
                    }
                    Action::Prompt(message) => {
                        err.push_str(&message);
                    }
                }
            }
        }
        return Ok(());
    }

    // Offline replay — mirrors `src/session/attach.ts` (`attachSession` with
    // `replay: true`): render the checkpoint snapshot first, then the output
    // frames (log kind 1). Resize (2) and marker (3) log frames are skipped,
    // exactly as the TypeScript viewer does.
    let rec = read_recording(dir, None).map_err(|e| e.to_string())?;
    if let Some(checkpoint) = &rec.checkpoint {
        let scrollback = checkpoint
            .get("scrollbackAnsi")
            .and_then(Value::as_str)
            .unwrap_or("");
        let screen = checkpoint
            .get("screenAnsi")
            .and_then(Value::as_str)
            .unwrap_or("");
        let _ = write!(out, "\x1b[0m\x1b[2J\x1b[H{scrollback}{screen}");
    }
    for frame in &rec.frames {
        if frame.kind != FRAME_OUTPUT {
            continue;
        }
        let _ = out.push_str(&String::from_utf8_lossy(&frame.data));
    }
    write_stdout(&out, &err, control);
    Ok(())
}

fn write_stdout(out: &str, err: &str, control: bool) {
    let _ = control;
    if !out.is_empty() {
        let mut so = std::io::stdout();
        let _ = so.write_all(out.as_bytes());
        let _ = so.flush();
    }
    if !err.is_empty() {
        let mut se = std::io::stderr();
        let _ = se.write_all(err.as_bytes());
        let _ = se.flush();
    }
}

/// A bounded stream of stdin bytes (replaces the raw terminal feed when the
/// viewer runs under a pipe).
struct StdInFeed {
    pending: Vec<Vec<u8>>,
}

impl StdInFeed {
    fn from_stdin(stdin: &str) -> Self {
        // In non-interactive mode treat the whole input as one chunk.
        if stdin.is_empty() {
            return Self { pending: Vec::new() };
        }
        Self {
            pending: vec![stdin.as_bytes().to_vec()],
        }
    }
    fn take(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending)
    }
}

fn opts(args: &[String]) -> (Option<&str>, bool, bool, u64) {
    let mut takeover = args
        .first()
        .map(String::as_str)
        == Some("takeover"); // override after id
    let mut control = false;
    let mut attempt = 0u64;
    let mut pos: Vec<&str> = Vec::new();
    for a in args {
        match a.as_str() {
            "--control" => control = true,
            "--write-me" => takeover = false,
            "--read-only" => takeover = false,
            f if f.starts_with("--attempt=") => {
                attempt = f.trim_start_matches("--attempt=").parse().unwrap_or(0)
            }
            f if f.starts_with("--") => {}
            p => pos.push(p),
        }
    }
    if takeover && pos.first().copied() == Some("takeover") {
        pos.remove(0);
    }
    let id = pos.first().copied();
    (id, takeover, control, attempt)
}

/// `pacer attach <id> [--control] [--attempt=<n>]`
pub fn attach(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let (Some(id), takeover, control, attempt) = opts(args) else {
        return CmdResult::fail(2, "usage: pacer attach <task-id> [--control] [--attempt=<n>]");
    };
    let dir = match attach_directory(env, id, (attempt >= 1).then_some(attempt)) {
        Ok(dir) => dir,
        Err(e) => return CmdResult::fail(2, format!("pacer: {e}")),
    };
    let label = env.get("TERM").cloned().unwrap_or_else(|| "cli".into());
    match run_viewer(
        &dir,
        env,
        takeover,
        control,
        &label,
        StdInFeed::from_stdin(stdin),
    ) {
        Ok(()) => CmdResult::ok(""),
        Err(e) => CmdResult::fail(2, format!("pacer: attach failed: {e}")),
    }
}

/// `pacer takeover <id>`
pub fn takeover(args: &[String], env: &Env, stdin: &str) -> CmdResult {
    let mut full = vec![String::from("takeover")];
    full.extend_from_slice(args);
    attach(&full, env, stdin)
}