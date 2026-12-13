//! Native attach client (`src/session/attach.ts`), run by `pacer attach`.
//!
//! It speaks session protocol 1.2 only (S5 drop-list item 1): every viewer that is not read-only
//! types into the shared PTY, and there is no controller to take, force or release. A host that
//! does not negotiate 1.2 is shown read-only. Recordings of any version still replay.
pub mod journal;

use crate::hub::frame_type;
use pacer_sessions::{
    attach::{Action, AttachKeys},
    framing::{WireDecoder, encode_record, wire},
    recording::read_recording,
    version::{SESSION_PROTOCOL, negotiate, parse_versions},
    viewer::{OUTPUT, SNAPSHOT, render_session_frame},
    viewer_admission::ViewerAdmission,
};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

/// Hands a takeover back for review (`task.hand_back`); the argument is who did it
/// (`cli:<terminal>`). It runs on a blocking thread.
#[derive(Clone)]
pub struct HandBack(pub std::sync::Arc<HandBackFn>);

/// The hand-back callback: `Err` carries the message shown in the viewer.
pub type HandBackFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;

impl std::fmt::Debug for HandBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HandBack")
    }
}

#[derive(Clone, Debug, Default)]
pub struct AttachOptions {
    pub replay: bool,
    pub attempt: Option<u64>,
    pub read_only: bool,
    pub hand_back: Option<HandBack>,
}

fn session_socket_path(dir: &Path) -> PathBuf {
    let path_file = dir.join("session.sock.path");
    if path_file.exists()
        && let Ok(text) = std::fs::read_to_string(path_file)
    {
        return PathBuf::from(text.trim());
    }
    dir.join("session.sock")
}

fn session_takeover(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join("session.json")) else {
        return false;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.get("takeover").and_then(Value::as_bool))
        .unwrap_or(false)
}

fn client_hello() -> Value {
    let pacer = std::env::var("PACER_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    json!({
        "versions": [SESSION_PROTOCOL[0], SESSION_PROTOCOL[1]],
        "pacer": pacer,
    })
}

fn viewer_label() -> String {
    std::env::var("TERM_PROGRAM")
        .or_else(|_| std::env::var("TERM"))
        .unwrap_or_else(|_| "cli".into())
}

fn terminal_size() -> (u16, u16) {
    (120, 40)
}

#[cfg(unix)]
fn stdin_is_tty() -> bool {
    nix::unistd::isatty(std::io::stdin()).unwrap_or(false)
}

#[cfg(not(unix))]
fn stdin_is_tty() -> bool {
    false
}

#[cfg(unix)]
mod raw_mode {
    use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
    use std::io::{self, stdin};

    pub struct Guard {
        saved: nix::sys::termios::Termios,
    }

    impl Guard {
        pub fn stdin() -> io::Result<Option<Self>> {
            let stdin = stdin();
            if !nix::unistd::isatty(&stdin).unwrap_or(false) {
                return Ok(None);
            }
            let saved =
                tcgetattr(&stdin).map_err(|error| io::Error::from_raw_os_error(error as i32))?;
            let mut term = saved.clone();
            term.local_flags &= !(LocalFlags::ECHO | LocalFlags::ICANON | LocalFlags::ISIG);
            tcsetattr(&stdin, SetArg::TCSANOW, &term)
                .map_err(|error| io::Error::from_raw_os_error(error as i32))?;
            Ok(Some(Self { saved }))
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let stdin = stdin();
            let _ = tcsetattr(&stdin, SetArg::TCSANOW, &self.saved);
        }
    }
}

pub async fn attach_session(dir: &Path, options: AttachOptions, label: &str) -> io::Result<i32> {
    let _label = label;
    if options.replay || dir.join("exit").exists() {
        replay_session(dir, &mut io::stdout().lock(), &mut io::stderr().lock())?;
        return Ok(0);
    }
    let socket_path = session_socket_path(dir);
    match live_attach(dir, &socket_path, &options).await {
        Ok(code) => Ok(code),
        Err(error) if dir.join("session.bridge.pid").exists() => Err(error),
        Err(_) => {
            replay_session(dir, &mut io::stdout().lock(), &mut io::stderr().lock())?;
            Ok(0)
        }
    }
}

/// The recording log's output record type (`recording_writer`).
const LOG_OUTPUT: u8 = 1;

pub fn replay_session(
    dir: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<()> {
    let read = read_recording(dir, None)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if let Some(checkpoint) = read.checkpoint {
        let data = serde_json::to_vec(&checkpoint)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        render_session_frame(SNAPSHOT, &data, stdout, stderr)?;
    }
    // Recording records are typed by the log (`1` output, `2` resize, `3` other), not by the
    // wire frame types: only output is drawn, as `src/session/attach.ts` does.
    for frame in read.frames {
        if frame.kind == LOG_OUTPUT {
            render_session_frame(OUTPUT, &frame.data, stdout, stderr)?;
        }
    }
    Ok(())
}

async fn live_attach(dir: &Path, socket_path: &Path, options: &AttachOptions) -> io::Result<i32> {
    let mut stream = UnixStream::connect(socket_path).await?;
    if dir.join("session.bridge.pid").exists() {
        admit_remote(&mut stream).await?;
    }

    let takeover = session_takeover(dir);
    let read_only = options.read_only || dir.join("session.bridge.pid").exists();
    let (cols, rows) = terminal_size();
    let mut hello = json!({
        "v": 1,
        "client": "cli",
        "label": viewer_label(),
        "cols": cols,
        "rows": rows,
    });
    if let (Some(hello_obj), Some(extra)) = (hello.as_object_mut(), client_hello().as_object()) {
        hello_obj.extend(extra.clone());
    }
    if read_only {
        hello["readOnly"] = json!(true);
    }
    send_frame(&mut stream, frame_type::HELLO, hello.to_string().as_bytes()).await?;

    let mut decoder = WireDecoder::default();
    let mut keys = AttachKeys::new(takeover);
    keys.set_read_only(read_only);
    keys.set_hand_back(options.hand_back.is_some());
    let hand_back = options.hand_back.as_ref();
    let mut negotiated = false;

    #[cfg(unix)]
    let _raw = raw_mode::Guard::stdin().ok().flatten();

    let mut socket_buf = [0u8; 8192];
    let mut stdin_buf = [0u8; 256];
    let mut stdin = tokio::io::stdin();
    let stdin_enabled = stdin_is_tty() && !read_only;

    loop {
        tokio::select! {
            read = stream.read(&mut socket_buf) => {
                let n = read?;
                if n == 0 {
                    break;
                }
                for frame in decoder.push(&socket_buf[..n]).map_err(io::Error::other)? {
                    if handle_socket_frame(
                        frame.kind,
                        &frame.data,
                        read_only,
                        &mut keys,
                        &mut negotiated,
                        &mut stream,
                    )
                    .await?
                    {
                        return Ok(0);
                    }
                }
            }
            read = stdin.read(&mut stdin_buf), if stdin_enabled => {
                let n = read?;
                if n == 0 {
                    break;
                }
                let mut actions = Vec::new();
                if keys.push(&stdin_buf[..n], &mut actions) {
                    break;
                }
                apply_actions(&mut stream, &mut actions, hand_back).await?;
            }
        }
    }
    Ok(0)
}

async fn admit_remote(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(b"PACER-VIEWER/1\n").await?;
    let mut admission = ViewerAdmission::new();
    let mut buf = [0u8; 256];
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "remote viewer admission closed",
            ));
        }
        let Some(result) = admission.push(&buf[..n]) else {
            continue;
        };
        return match result {
            Ok(None) => Ok(()),
            Ok(Some(reason)) => Err(io::Error::new(io::ErrorKind::PermissionDenied, reason)),
            Err(error) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                error.to_string(),
            )),
        };
    }
}

/// The first control frame carries the host's protocol range. On 1.2 the viewer types (unless
/// read-only) and reports its size; a host without 1.2 is watched read-only.
async fn handle_socket_frame(
    kind: u8,
    data: &[u8],
    read_only: bool,
    keys: &mut AttachKeys,
    negotiated: &mut bool,
    stream: &mut UnixStream,
) -> io::Result<bool> {
    if kind == frame_type::CONTROL && !*negotiated {
        *negotiated = true;
        let state: Value = serde_json::from_slice(data).map_err(io::Error::other)?;
        let minor = negotiate(
            parse_versions(state.get("versions").unwrap_or(&Value::Null)),
            SESSION_PROTOCOL,
        );
        let typing = minor.is_some() && !read_only;
        keys.shared_host(!typing);
        if typing {
            send_frame(stream, frame_type::FOCUS, b"{}").await?;
            send_size(stream).await?;
        } else if !read_only {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(
                stderr,
                "This session runs on an older pacer; watching read-only."
            );
        }
    }
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    render_session_frame(kind, data, &mut stdout, &mut stderr)
}

async fn send_size(stream: &mut UnixStream) -> io::Result<()> {
    let (cols, rows) = terminal_size();
    let body = json!({ "cols": cols, "rows": rows });
    send_frame(stream, frame_type::SIZE, body.to_string().as_bytes()).await
}

async fn send_frame(stream: &mut UnixStream, kind: u8, data: &[u8]) -> io::Result<()> {
    let packet = wire(kind, data).map_err(io::Error::other)?;
    stream.write_all(&packet).await?;
    stream.flush().await?;
    Ok(())
}

async fn apply_actions(
    stream: &mut UnixStream,
    actions: &mut Vec<Action>,
    hand_back: Option<&HandBack>,
) -> io::Result<()> {
    for action in std::mem::take(actions) {
        match action {
            Action::Frame(kind, data) => send_frame(stream, kind, &data).await?,
            Action::Prompt(message) => {
                let mut stderr = io::stderr().lock();
                let _ = stderr.write_all(message.as_bytes());
            }
            Action::HandBack => {
                let Some(HandBack(hand_back)) = hand_back.cloned() else {
                    continue;
                };
                let _ = writeln!(io::stderr().lock(), "Handing the task back for review.");
                let by = format!("cli:{}", viewer_label());
                let outcome = tokio::task::spawn_blocking(move || hand_back(&by))
                    .await
                    .unwrap_or_else(|_| Err("hand back failed".into()));
                if let Err(error) = outcome {
                    let cleaned: String = error
                        .chars()
                        .filter(|c| !matches!(*c, '\0'..='\x1f' | '\x7f'))
                        .collect();
                    let _ = writeln!(
                        io::stderr().lock(),
                        "Could not hand the task back: {cleaned}"
                    );
                }
            }
        }
    }
    Ok(())
}

/// Write a minimal offline recording (header + optional output) for tests.
pub fn write_test_recording(dir: &Path, output: &[u8]) -> io::Result<()> {
    use pacer_sessions::framing::{LogHeader, encode_header};
    std::fs::create_dir_all(dir)?;
    let header = encode_header(&LogHeader {
        cols: 80,
        rows: 24,
        started_at: 0.0,
        generation: 0,
        output_offset: None,
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let record = encode_record(LOG_OUTPUT, 0.0, output);
    std::fs::write(dir.join("session.log"), [header, record].concat())?;
    Ok(())
}
