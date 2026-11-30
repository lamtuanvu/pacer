//! Replay the recorded TypeScript `session io` frames against the native binary.
#![allow(clippy::unwrap_used)]

use serde_json::Value;
use std::{
    fs,
    io::{Read, Write as IoWrite},
    net::TcpListener,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tungstenite::{
    Message, accept_hdr,
    handshake::server::{Callback, ErrorResponse},
};

#[derive(Debug, serde::Deserialize)]
struct Golden {
    schema: u32,
    argv: Vec<String>,
    stdin: String,
    auth: String,
    expect: Expect,
    #[serde(default)]
    error_cases: Vec<ErrorCase>,
}

#[derive(Debug, serde::Deserialize)]
struct ErrorCase {
    name: String,
    argv: Vec<String>,
    expect: Expect,
}

#[derive(Debug, serde::Deserialize)]
struct Expect {
    code: i32,
    stdout: String,
    stderr: String,
}

struct AuthCallback(Arc<Mutex<String>>);

impl Callback for AuthCallback {
    fn on_request(
        self,
        request: &http::Request<()>,
        response: http::Response<()>,
    ) -> Result<http::Response<()>, ErrorResponse> {
        if let Some(value) = request.headers().get("authorization") {
            *self.0.lock().unwrap() = value.to_str().unwrap_or_default().to_owned();
        }
        Ok(response)
    }
}

fn respond(stream: &mut std::net::TcpStream, status: u16, headers: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        404 => "NOT FOUND",
        _ => "OK",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn wire(frame_type: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![frame_type];
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn server() -> (u16, Arc<Mutex<String>>, std::sync::mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let auth = Arc::new(Mutex::new(String::new()));
    let callback_auth = Arc::clone(&auth);
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        while stop_rx.try_recv().is_err() {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(_) => break,
            };
            let mut peek = [0u8; 1024];
            let length = stream.peek(&mut peek).unwrap_or(0);
            let head = String::from_utf8_lossy(&peek[..length]).to_ascii_lowercase();
            if head.contains("upgrade: websocket") {
                let mut socket = match accept_hdr(stream, AuthCallback(callback_auth.clone())) {
                    Ok(socket) => socket,
                    Err(_) => continue,
                };
                loop {
                    match socket.read() {
                        Ok(Message::Text(text)) => {
                            let value: Value = serde_json::from_str(&text).unwrap_or_default();
                            if value.get("type").and_then(Value::as_str) == Some("hello") {
                                let _ = socket.write(Message::Text(
                                    r#"{"type":"control","you":false}"#.into(),
                                ));
                            }
                            if value.get("type").and_then(Value::as_str) == Some("take") {
                                let _ = socket.write(Message::Text(
                                    r#"{"type":"control","you":true}"#.into(),
                                ));
                            }
                            let _ = socket.flush();
                        }
                        Ok(Message::Binary(data)) => {
                            let _ = socket.write(Message::Binary(wire(3, b"got it").into()));
                            let _ =
                                socket.write(Message::Text(r#"{"type":"exit","code":0}"#.into()));
                            let _ = socket.flush();
                            let _ = data;
                        }
                        Ok(Message::Close(_)) => break,
                        Ok(_) => {}
                        Err(error) if matches!(error, tungstenite::Error::Io(_)) => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            } else {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut bytes = Vec::new();
                let mut byte = [0u8; 1];
                while !bytes.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    bytes.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&bytes);
                if request.starts_with("GET /health ") {
                    respond(
                        &mut stream,
                        200,
                        "x-pacer: 1\r\ncontent-type: application/json\r\n",
                        r#"{"ok":true}"#,
                    );
                } else if request.starts_with("GET /v3/hello ") {
                    respond(
                        &mut stream,
                        200,
                        "content-type: application/json\r\n",
                        r#"{"protocol":"3.0.0","pacer":"test","ops":[],"events":[]}"#,
                    );
                } else {
                    respond(&mut stream, 404, "content-type: application/json\r\n", "{}");
                }
            }
        }
    });
    (port, auth, stop_tx)
}

#[test]
fn session_io_replays_the_recorded_frames() {
    let text = include_str!("../../cli/tests/golden/cli/session-io.json");
    let golden: Golden = serde_json::from_str(text).unwrap();
    assert_eq!(golden.schema, 1);
    let (port, auth, stop) = server();
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("pacer-home");
    let user = temp.path().join("user");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&user).unwrap();
    fs::write(home.join("token"), "test-token\n").unwrap();
    let mut argv = vec!["session".to_owned(), "io".to_owned()];
    argv.extend(golden.argv.clone());
    let mut command = Command::new(env!("CARGO_BIN_EXE_pacer"));
    for name in [
        "PACER_ROLE",
        "PACER_WORK_GRANT",
        "PACER_RUN_GRANT",
        "PACER_ASSISTANT_GRANT",
        "PACER_API",
        "PACER_PORT",
        "PACER_PLANNER_SESSION",
        "CLAUDECODE",
        "CODEX_THREAD_ID",
        "CODEX_SANDBOX",
    ] {
        command.env_remove(name);
    }
    let mut child = command
        .args(&argv)
        .env("HOME", &user)
        .env("PACER_HOME", &home)
        .env("PACER_PORT", port.to_string())
        .env("TZ", "Asia/Ho_Chi_Minh")
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_CORE_ARGV", r#"["/nonexistent/pacer-core"]"#)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(golden.stdin.as_bytes()).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let _ = stop.send(());
    assert_eq!(output.status.code().unwrap_or(1), golden.expect.code);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        golden.expect.stdout
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        golden.expect.stderr
    );
    assert_eq!(*auth.lock().unwrap(), golden.auth);

    for case in &golden.error_cases {
        let mut argv = vec!["session".to_owned(), "io".to_owned()];
        argv.extend(case.argv.clone());
        let mut command = Command::new(env!("CARGO_BIN_EXE_pacer"));
        for name in [
            "PACER_ROLE",
            "PACER_WORK_GRANT",
            "PACER_RUN_GRANT",
            "PACER_ASSISTANT_GRANT",
            "PACER_PORT",
            "PACER_PLANNER_SESSION",
            "CLAUDECODE",
            "CODEX_THREAD_ID",
            "CODEX_SANDBOX",
        ] {
            command.env_remove(name);
        }
        let output = command
            .args(&argv)
            .env("HOME", &user)
            .env("PACER_HOME", &home)
            .env("PACER_API", "inprocess")
            .env("TZ", "Asia/Ho_Chi_Minh")
            .env("PACER_NO_SELF_REPAIR", "1")
            .env("PACER_CORE_ARGV", r#"["/nonexistent/pacer-core"]"#)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code().unwrap_or(1),
            case.expect.code,
            "{}: exit code",
            case.name
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            case.expect.stdout,
            "{}: stdout",
            case.name
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            case.expect.stderr,
            "{}: stderr",
            case.name
        );
    }
}
