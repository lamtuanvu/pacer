//! Native attach client (`src/session/attach.ts`).
use crate::hub::frame_type;
use pacer_sessions::{
    attach::{Action, AttachKeys},
    framing::{WireDecoder, encode_record, wire},
    recording::read_recording,
    version::{SESSION_PROTOCOL, negotiate, parse_versions},
    viewer::{EXIT, OUTPUT, SNAPSHOT, render_session_frame},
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

#[derive(Clone, Debug, Default)]
pub struct AttachOptions {
    pub replay: bool,
    pub attempt: Option<u64>,
    pub control: bool,
    pub force: bool,
    pub read_only: bool,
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
    for frame in read.frames {
        if frame.kind == OUTPUT {
            render_session_frame(OUTPUT, &frame.data, stdout, stderr)?;
        }
        if frame.kind == EXIT && render_session_frame(EXIT, &frame.data, stdout, stderr)? {
            break;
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
    let mut shared: Option<bool> = None;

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
                        &frame.kind,
                        &frame.data,
                        options,
                        read_only,
                        &mut keys,
                        &mut shared,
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
                apply_actions(&mut stream, &mut actions).await?;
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

async fn handle_socket_frame(
    kind: &u8,
    data: &[u8],
    options: &AttachOptions,
    read_only: bool,
    keys: &mut AttachKeys,
    shared: &mut Option<bool>,
    stream: &mut UnixStream,
) -> io::Result<bool> {
    if *kind == frame_type::CONTROL && shared.is_none() {
        let state: Value = serde_json::from_slice(data).map_err(io::Error::other)?;
        let negotiated = negotiate(
            parse_versions(state.get("versions").unwrap_or(&Value::Null)),
            SESSION_PROTOCOL,
        );
        let is_shared = negotiated.is_some_and(|minor| minor >= 2);
        *shared = Some(is_shared);
        if is_shared {
            keys.shared_host(read_only);
            if !read_only {
                send_frame(stream, frame_type::FOCUS, b"{}").await?;
                send_size(stream).await?;
            }
        } else if options.control && !read_only {
            let mut actions = Vec::new();
            keys.take(options.force, &mut actions);
            apply_actions(stream, &mut actions).await?;
        }
    }
    if *kind == frame_type::CONTROL && shared == &Some(false) {
        let state: Value = serde_json::from_slice(data).map_err(io::Error::other)?;
        let you = state.get("you").and_then(Value::as_bool) == Some(true) && !read_only;
        let mut actions = Vec::new();
        keys.control_state(
            you,
            state.get("controller").and_then(Value::as_str),
            state.get("reason").and_then(Value::as_str),
            &mut actions,
        );
        apply_actions(stream, &mut actions).await?;
        if you {
            send_size(stream).await?;
        }
        if !you
            && let Some(controller) = state.get("controller").and_then(Value::as_str)
            && state.get("reason").and_then(Value::as_str) != Some("refused")
        {
            let cleaned: String = controller
                .chars()
                .filter(|c| !matches!(*c, '\0'..='\x1f' | '\x7f'))
                .collect();
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "Control is held from {cleaned}.");
        }
    }
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    render_session_frame(*kind, data, &mut stdout, &mut stderr)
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

async fn apply_actions(stream: &mut UnixStream, actions: &mut Vec<Action>) -> io::Result<()> {
    for action in std::mem::take(actions) {
        match action {
            Action::Frame(kind, data) => send_frame(stream, kind, &data).await?,
            Action::Prompt(message) => {
                let mut stderr = io::stderr().lock();
                let _ = stderr.write_all(message.as_bytes());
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
    let record = encode_record(OUTPUT, 0.0, output);
    std::fs::write(dir.join("session.log"), [header, record].concat())?;
    Ok(())
}
