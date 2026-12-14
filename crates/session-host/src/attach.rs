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
    #[cfg(unix)]
    {
        terminal_dimensions(io::stdout())
    }
    #[cfg(not(unix))]
    {
        (120, 40)
    }
}
#[cfg(unix)]
fn terminal_dimensions(fd: impl std::os::fd::AsFd) -> (u16, u16) {
    rustix::termios::tcgetwinsize(fd)
        .ok()
        .map(|size| {
            (
                if size.ws_col > 0 { size.ws_col } else { 120 },
                if size.ws_row > 0 { size.ws_row } else { 40 },
            )
        })
        .unwrap_or((120, 40))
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
    use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
    use std::{
        io::{self, stdin},
        os::fd::{AsFd, OwnedFd},
    };

    pub struct Guard {
        saved: nix::sys::termios::Termios,
        fd: OwnedFd,
    }

    impl Guard {
        pub fn stdin() -> io::Result<Option<Self>> {
            let stdin = stdin();
            if !nix::unistd::isatty(&stdin).unwrap_or(false) {
                return Ok(None);
            }
            Self::new(stdin.as_fd().try_clone_to_owned()?).map(Some)
        }

        fn new(fd: OwnedFd) -> io::Result<Self> {
            let saved =
                tcgetattr(&fd).map_err(|error| io::Error::from_raw_os_error(error as i32))?;
            let mut term = saved.clone();
            cfmakeraw(&mut term);
            tcsetattr(&fd, SetArg::TCSANOW, &term)
                .map_err(|error| io::Error::from_raw_os_error(error as i32))?;
            Ok(Self { saved, fd })
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            while let Err(nix::errno::Errno::EINTR) =
                tcsetattr(&self.fd, SetArg::TCSANOW, &self.saved)
            {}
        }
    }
    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used)]
        use super::*;
        fn assert_restored(
            actual: &nix::sys::termios::Termios,
            original: &nix::sys::termios::Termios,
        ) {
            // macOS sets PENDIN when canonical input is re-enabled. This is
            // kernel input-queue bookkeeping, not an unrestored terminal mode.
            use nix::sys::termios::LocalFlags;
            assert_eq!(
                actual.local_flags & !LocalFlags::PENDIN,
                original.local_flags & !LocalFlags::PENDIN
            );
            assert_eq!(actual.input_flags, original.input_flags);
            assert_eq!(actual.output_flags, original.output_flags);
            assert_eq!(actual.control_flags, original.control_flags);
            assert_eq!(actual.control_chars, original.control_chars);
        }
        #[test]
        fn viewer_uses_real_terminal_dimensions() {
            let size = nix::pty::Winsize {
                ws_row: 33,
                ws_col: 91,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let pty = nix::pty::openpty(Some(&size), None).unwrap();
            assert_eq!(super::super::terminal_dimensions(&pty.slave), (91, 33));
        }
        #[test]
        fn raw_terminal_restores_after_error_and_panic() {
            let pty = nix::pty::openpty(None, None).unwrap();
            let original = tcgetattr(&pty.slave).unwrap();
            let result = std::panic::catch_unwind(|| {
                let _guard = Guard::new(pty.slave.as_fd().try_clone_to_owned().unwrap()).unwrap();
                let raw = tcgetattr(&pty.slave).unwrap();
                assert!(
                    !raw.local_flags
                        .contains(nix::sys::termios::LocalFlags::ICANON)
                );
                assert!(
                    !raw.output_flags
                        .contains(nix::sys::termios::OutputFlags::OPOST)
                );
                panic!("test unwinding");
            });
            assert!(result.is_err());
            assert_restored(&tcgetattr(&pty.slave).unwrap(), &original);
            {
                let _guard = Guard::new(pty.slave.as_fd().try_clone_to_owned().unwrap()).unwrap();
            }
            assert_restored(&tcgetattr(&pty.slave).unwrap(), &original);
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
    // Keep signal cancellation outside every socket write and hand-back await.
    // Cancelling the inner future drops its raw-terminal guard immediately.
    let mut signals = ExitSignals::new()?;
    tokio::select! {
        code=signals.recv()=>Ok(code),
        result=live_attach_inner(dir,socket_path,options)=>result,
    }
}

async fn live_attach_inner(
    dir: &Path,
    socket_path: &Path,
    options: &AttachOptions,
) -> io::Result<i32> {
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
    let mut typing = false;

    let mut resize_signal =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    #[cfg(unix)]
    let _raw = raw_mode::Guard::stdin()?;

    let mut socket_buf = [0u8; 8192];
    let mut stdin_buf = [0u8; 256];
    let mut stdin = tokio::io::stdin();
    let stdin_enabled = stdin_is_tty();

    loop {
        tokio::select! {
            _ = resize_signal.recv(), if typing => {send_size(&mut stream).await?;}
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
                        &mut typing,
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
    typing: &mut bool,
    stream: &mut UnixStream,
) -> io::Result<bool> {
    if kind == frame_type::CONTROL && !*negotiated {
        *negotiated = true;
        let state: Value = serde_json::from_slice(data).map_err(io::Error::other)?;
        let minor = negotiate(
            parse_versions(state.get("versions").unwrap_or(&Value::Null)),
            SESSION_PROTOCOL,
        );
        *typing = minor.is_some() && !read_only;
        keys.shared_host(!*typing);
        if *typing {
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

/// Synchronous fatal faults, SIGKILL and SIGSTOP cannot be recovered by this
/// async viewer. Catch asynchronous default-termination and job-control signals
/// before raw mode, so those exits always pass through the terminal guard.
#[cfg(unix)]
struct ExitSignals(Vec<(i32, tokio::signal::unix::Signal)>);
#[cfg(unix)]
impl ExitSignals {
    fn new() -> io::Result<Self> {
        use nix::libc::{
            SIGALRM, SIGHUP, SIGINT, SIGPIPE, SIGPROF, SIGQUIT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU,
            SIGUSR1, SIGUSR2, SIGVTALRM, SIGXCPU, SIGXFSZ,
        };
        use tokio::signal::unix::{SignalKind, signal};
        let streams = [
            SIGINT, SIGTERM, SIGHUP, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU, SIGUSR1, SIGUSR2, SIGALRM,
            SIGVTALRM, SIGPROF, SIGXCPU, SIGXFSZ, SIGPIPE,
        ]
        .into_iter()
        .map(|number| signal(SignalKind::from_raw(number)).map(|stream| (number, stream)))
        .collect::<io::Result<Vec<_>>>()?;
        Ok(Self(streams))
    }
    async fn recv(&mut self) -> i32 {
        std::future::poll_fn(|cx| {
            for (number, stream) in &mut self.0 {
                if stream.poll_recv(cx).is_ready() {
                    return std::task::Poll::Ready(128 + *number);
                }
            }
            std::task::Poll::Pending
        })
        .await
    }
}
