//! JSON session I/O over the existing authenticated WebSocket route.
use super::valid_id;
use crate::{
    error::{CliError, code_name},
    invocation::Invocation,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use pacer_foundation::api::Code;
use pacer_sessions::framing::{WireDecoder, wire};
use serde_json::{Value, json};
use std::{io::Write, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

fn error(code: Code, message: &str) -> CliError {
    CliError::new(code, message)
}
fn number(inv: &Invocation<'_>, flag: &str, default: u64) -> Result<u64, CliError> {
    match inv.args.flag(flag) {
        None => Ok(default),
        Some(value) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => value
            .parse::<u64>()
            .ok()
            .filter(|n| *n <= 9_007_199_254_740_991)
            .ok_or_else(|| CliError::invalid("Offsets and timeout must be integers")),
        _ => Err(CliError::invalid("Offsets and timeout must be integers")),
    }
}
fn emit(mut value: Value, id: &str) -> Result<(), CliError> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| CliError::invalid("Invalid session frame"))?;
    object.insert("task_id".into(), json!(id));
    writeln!(std::io::stdout().lock(), "{value}")
        .map_err(|_| error(Code::Internal, "Session I/O failed"))
}
async fn line(
    input: &mut BufReader<tokio::io::Stdin>,
    bytes: &mut Vec<u8>,
) -> Result<Option<String>, CliError> {
    loop {
        let data = input
            .fill_buf()
            .await
            .map_err(|_| error(Code::Internal, "Session input failed"))?;
        if data.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Ok(Some(
                    String::from_utf8_lossy(&std::mem::take(bytes)).into_owned(),
                ))
            };
        }
        let end = data.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(data.len());
        if bytes.len() + n > 256 * 1024 {
            return Err(error(Code::TooLarge, "Session input line exceeds 256 KiB"));
        }
        bytes.extend_from_slice(&data[..n]);
        input.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(
                String::from_utf8_lossy(&std::mem::take(bytes)).into_owned(),
            ));
        }
    }
}
pub(super) fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = run_blocking(inv);
    match result {
        Ok(()) => Ok(0),
        Err(error) => {
            let mut body = json!({"code":code_name(error.code),"message":error.message});
            if let Some(hint) = error.hint {
                body["hint"] = json!(hint);
            }
            inv.io.error_line(&json!({"error":body}).to_string());
            Ok(
                if matches!(error.code, Code::InvalidInput | Code::TooLarge) {
                    2
                } else {
                    1
                },
            )
        }
    }
}
fn run_blocking(inv: &Invocation<'_>) -> Result<(), CliError> {
    let id = inv.args.pos(1).unwrap_or("");
    if !valid_id(id) {
        return Err(CliError::invalid("session io requires a task ID"));
    }
    if inv.args.positionals.len() != 2
        || inv
            .args
            .flags
            .iter()
            .any(|(name, _)| !["json", "control", "force", "from", "timeout"].contains(name))
    {
        return Err(CliError::invalid("Unknown or repeated session io argument"));
    }
    let timeout = number(inv, "timeout", 600)?;
    let from = inv
        .args
        .has("from")
        .then(|| number(inv, "from", 0))
        .transpose()?;
    if !(1..=3000).contains(&timeout) || (inv.args.has("force") && !inv.args.has("control")) {
        return Err(CliError::invalid(
            "Timeout must be 1–3000 seconds; --force requires --control",
        ));
    }
    let (base, token) = super::super::attachment::endpoint(inv.env)?;
    let url = format!(
        "{}/v3/tasks/{id}/session{}",
        base.replacen("http:", "ws:", 1),
        from.map(|n| format!("?from={n}")).unwrap_or_default()
    );
    let mut request = url
        .into_client_request()
        .map_err(|_| error(Code::Internal, "Session handshake failed"))?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}")
            .parse()
            .map_err(|_| error(Code::Internal, "Session handshake failed"))?,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| error(Code::Internal, "Session I/O failed"))?;
    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(timeout), async {
            let (mut ws, _) = tokio_tungstenite::connect_async(request).await.map_err(|_| error(Code::Internal, "Session handshake failed"))?;
            let mut hello = json!({"type":"hello","v":1,"client":"cli","label":"agent","cols":120,"rows":40,"versions":pacer_sessions::version::SESSION_PROTOCOL,"pacer":env!("CARGO_PKG_VERSION")});
            if let Some(from) = from { hello["from"] = json!(from); }
            ws.send(Message::Text(hello.to_string().into())).await.map_err(|_| error(Code::Internal, "Session connection failed"))?;
            let mut waiting = inv.args.has("control");
            if waiting { ws.send(Message::Text(json!({"type":"take","force":inv.args.has("force")}).to_string().into())).await.map_err(|_| error(Code::Internal, "Session connection failed"))?; }
            let mut controlling = false;
            let mut decoder = WireDecoder::default();
            let mut input = BufReader::new(tokio::io::stdin());
            let mut input_open = true;
            let mut pending_line = Vec::new();
            loop {
                tokio::select! {
                    message = ws.next() => {
                        match message {
                            Some(Ok(Message::Text(text))) => {
                                let value: Value = serde_json::from_str(&text).map_err(|_| CliError::invalid("Invalid session frame"))?;
                                if value["type"] == "control" {
                                    controlling = value["you"] == true;
                                    if controlling { waiting = false; }
                                    else if matches!(value["reason"].as_str(), Some("refused" | "read-only")) && waiting { return Err(error(Code::Conflict, "Session control was refused").hint("Another viewer may hold control; use --force only when requested.")); }
                                }
                                let done = value["type"] == "exit";
                                emit(value, id)?;
                                if done { let _ = ws.close(None).await; return Ok(()); }
                            }
                            Some(Ok(Message::Binary(bytes))) => {
                                for frame in decoder.push(&bytes).map_err(|_| CliError::invalid("Invalid session frame"))? {
                                    if frame.kind != 3 { return Err(CliError::invalid("Unexpected binary session frame")); }
                                    emit(json!({"type":"output","base64":STANDARD.encode(frame.data)}), id)?;
                                }
                            }
                            Some(Ok(Message::Ping(bytes))) => { ws.send(Message::Pong(bytes)).await.map_err(|_| error(Code::Internal, "Session connection failed"))?; }
                            Some(Ok(Message::Close(_))) | None => return Err(error(Code::Internal, "Session connection closed before exit or detach")),
                            Some(Err(_)) => return Err(error(Code::Internal, "Session connection failed")),
                            _ => {}
                        }
                    }
                    value = line(&mut input, &mut pending_line), if input_open && !waiting => {
                        let Some(text) = value? else {input_open = false; continue;};
                        let value: Value = serde_json::from_str(&text).map_err(|_| CliError::invalid("Session input must be newline-delimited JSON"))?;
                        if !value.is_object() { return Err(CliError::invalid("Invalid session message")); }
                        let message = match value["type"].as_str() {
                            Some("detach") => {let _ = ws.close(None).await; return Ok(());}
                            Some("take") => {waiting = true; Message::Text(json!({"type":"take","force":value["force"] == true}).to_string().into())}
                            Some("release") => {controlling = false; Message::Text(json!({"type":"release"}).to_string().into())}
                            _ if !controlling => return Err(error(Code::Conflict, "Acquire session control before sending input or resizing")),
                            Some("input") => {
                                let bytes = match (value.get("text"), value.get("base64")) {
                                    (Some(Value::String(text)), None) => text.as_bytes().to_vec(),
                                    (None, Some(Value::String(bytes))) => STANDARD.decode(bytes).map_err(|_| CliError::invalid("Use input, size, take, release or detach messages"))?,
                                    _ => return Err(CliError::invalid("Use input, size, take, release or detach messages")),
                                };
                                Message::Binary(wire(10, &bytes).map_err(|_| CliError::invalid("Invalid session frame"))?.into())
                            }
                            Some("size") if value["cols"].as_u64().is_some_and(|n| (1..=1000).contains(&n)) && value["rows"].as_u64().is_some_and(|n| (1..=500).contains(&n)) => Message::Text(json!({"type":"size","cols":value["cols"],"rows":value["rows"]}).to_string().into()),
                            _ => return Err(CliError::invalid("Use input, size, take, release or detach messages")),
                        };
                        ws.send(message).await.map_err(|_| error(Code::Internal, "Session connection failed"))?;
                    }
                }
            }
        }).await.map_err(|_| error(Code::Conflict, "Session observation timed out; the session continues"))?
    });
    // Tokio's stdin helper may still be blocked in read after a socket exit/detach.
    runtime.shutdown_background();
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::{VERBS, args::Parsed, client, env::CliEnv, invocation as router};
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        os::unix::fs::PermissionsExt,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    struct Peer {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for Peer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    fn rejected_session_handshake_never_retries_with_the_owner_bearer() {
        // Exercise the handler's scoped endpoint directly. The public dispatcher additionally
        // refuses grant callers before this handler; a future role-table change cannot turn
        // an authentication failure here into an owner-token retry.
        let root = tempfile::tempdir().unwrap();
        let grant = format!("pwg_{}", "a".repeat(64));
        let token = root.path().join("token");
        std::fs::write(&token, "tempting-owner-token").unwrap();
        std::fs::set_permissions(token, std::fs::Permissions::from_mode(0o600)).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let mut peer = Peer { stop, thread: None };
        peer.thread = Some(std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !stopped.load(Ordering::SeqCst) && Instant::now() < deadline {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                requests.lock().unwrap().push(head.clone());
                let (status, body) = if head.starts_with("GET /v3/hello ") {
                    (200, r#"{"protocol":"3.0.0","ops":[]}"#)
                } else {
                    (401, "scoped authentication refused")
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }));
        let env = CliEnv::from_vars(HashMap::from([
            ("HOME".into(), root.path().display().to_string()),
            ("PACER_HOME".into(), root.path().display().to_string()),
            ("PACER_PORT".into(), port.to_string()),
            ("PACER_WORK_GRANT".into(), grant.clone()),
            ("PACER_LOGIN_ENV".into(), "off".into()),
        ]));
        let verb = VERBS.iter().find(|v| v.path == ["session"]).unwrap();
        let args = Parsed {
            positionals: vec!["io".into(), "t-20261214-000000-c506".into()],
            flags: vec![("timeout", "1".into()), ("json", String::new())],
            ..Parsed::default()
        };
        let (io, result, _) = router::execute(verb, args, &env, client::Options::default());
        assert_eq!(result.unwrap(), 1);
        assert!(String::from_utf8_lossy(&io.err).contains("Session handshake failed"));
        std::thread::sleep(Duration::from_millis(100));
        drop(peer);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "no handshake or owner-token retry: {seen:?}");
        assert!(seen[0].starts_with("GET /v3/hello "));
        assert!(seen[1].starts_with("GET /v3/tasks/t-20261214-000000-c506/session "));
        for head in seen.iter() {
            assert!(
                head.to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {grant}"))
            );
            assert!(!head.contains("tempting-owner-token"));
        }
    }
}
