#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::Ctx;
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Response {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn serve(responses: Vec<Response>) -> (u16, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    let handle = std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if stream.read(&mut byte).unwrap() == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&request).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    (name.eq_ignore_ascii_case("content-length"))
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if length > 0 {
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
            }
            let headers = response
                .headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"))
                .collect::<String>();
            write!(
                stream,
                "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{}",
                response.status,
                response.reason,
                response.body.len(),
                response.body
            )
            .unwrap();
        }
    });
    (port, count, handle)
}

fn health(status: u16, pacer_header: bool) -> Response {
    let mut headers = Vec::new();
    if pacer_header {
        headers.push(("x-pacer", "1".into()));
    }
    Response {
        status,
        reason: if status == 200 { "OK" } else { "NO" },
        headers,
        body: r#"{"ok":true}"#.into(),
    }
}

fn ctx(home: &std::path::Path, env: Vec<(&str, &str)>) -> Ctx {
    let mut vars = HashMap::from([
        ("HOME".into(), home.display().to_string()),
        (
            "PACER_HOME".into(),
            home.join(".pacer").display().to_string(),
        ),
    ]);
    for (key, value) in env {
        vars.insert(key.into(), value.into());
    }
    Ctx::with(
        PathBuf::from(home),
        home.join(".pacer"),
        vars,
        1_800_000_000.0,
    )
}

fn opts() -> ConnectOpts {
    ConnectOpts {
        allow_fallback: true,
        timeout_ms: None,
    }
}

#[test]
fn a_work_grant_uses_http_without_a_health_probe() {
    let (port, count, thread) = serve(vec![]);
    let home = tempfile::tempdir().unwrap();
    let ctx = ctx(
        home.path(),
        vec![
            ("PACER_WORK_GRANT", "pwg_x"),
            ("PACER_PORT", &port.to_string()),
        ],
    );
    let client = Client::connect(&ctx, opts()).unwrap();
    assert_eq!(client.kind(), "http");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    drop(client);
    thread.join().unwrap();
}

#[test]
fn an_executor_without_a_grant_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let ctx = ctx(home.path(), vec![("PACER_ROLE", "executor")]);
    let error = Client::connect(&ctx, opts()).unwrap_err();
    assert_eq!(error.code, "not_allowed");
    assert_eq!(
        error.message,
        "Executor client requires a scoped work grant"
    );
}

#[test]
fn a_token_and_a_live_service_select_http() {
    let (port, _, thread) = serve(vec![health(200, true)]);
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".pacer")).unwrap();
    std::fs::write(home.path().join(".pacer/token"), " tok \n").unwrap();
    let ctx = ctx(home.path(), vec![("PACER_PORT", &port.to_string())]);
    assert_eq!(Client::connect(&ctx, opts()).unwrap().kind(), "http");
    thread.join().unwrap();
}

#[test]
fn a_service_without_the_pacer_header_is_not_selected() {
    let (port, _, thread) = serve(vec![health(200, false)]);
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".pacer")).unwrap();
    std::fs::write(home.path().join(".pacer/token"), "tok").unwrap();
    let ctx = ctx(home.path(), vec![("PACER_PORT", &port.to_string())]);
    assert_eq!(Client::connect(&ctx, opts()).unwrap().kind(), "inprocess");
    thread.join().unwrap();
}

#[test]
fn an_empty_token_falls_back_in_process() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".pacer")).unwrap();
    std::fs::write(home.path().join(".pacer/token"), "  \n").unwrap();
    let ctx = ctx(home.path(), vec![]);
    assert_eq!(Client::connect(&ctx, opts()).unwrap().kind(), "inprocess");
}

#[test]
fn inprocess_configuration_does_not_probe() {
    let (port, count, _) = serve(vec![health(200, true)]);
    let home = tempfile::tempdir().unwrap();
    let ctx = ctx(
        home.path(),
        vec![
            ("PACER_API", "inprocess"),
            ("PACER_PORT", &port.to_string()),
        ],
    );
    assert_eq!(Client::connect(&ctx, opts()).unwrap().kind(), "inprocess");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_down_service_can_refuse_fallback() {
    let home = tempfile::tempdir().unwrap();
    let ctx = ctx(home.path(), vec![("PACER_PORT", "1")]);
    let error = Client::connect(
        &ctx,
        ConnectOpts {
            allow_fallback: false,
            timeout_ms: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "not_allowed");
    assert_eq!(error.message, "The selected service is unavailable");
    assert_eq!(
        error.hint.as_deref(),
        Some("Start pacer serve on the selected PACER_PORT; local fallback is disabled.")
    );
}

#[test]
fn http_operation_errors_keep_their_code_message_and_hint() {
    let (port, _, thread) = serve(vec![
        health(200, true),
        Response {
            status: 409,
            reason: "CONFLICT",
            headers: Vec::new(),
            body: r#"{"error":{"code":"conflict","message":"m","hint":"h"}}"#.into(),
        },
    ]);
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".pacer")).unwrap();
    std::fs::write(home.path().join(".pacer/token"), "tok").unwrap();
    let ctx = ctx(home.path(), vec![("PACER_PORT", &port.to_string())]);
    let client = Client::connect(&ctx, opts()).unwrap();
    let error = client.call("task.get", json!({})).unwrap_err();
    assert_eq!(error.code, "conflict", "message: {}", error.message);
    assert_eq!(error.message, "m");
    assert_eq!(error.hint.as_deref(), Some("h"));
    thread.join().unwrap();
}

#[test]
fn a_plain_401_body_is_a_not_allowed_error() {
    let (port, _, thread) = serve(vec![
        health(200, true),
        Response {
            status: 401,
            reason: "UNAUTHORIZED",
            headers: Vec::new(),
            body: "nope".into(),
        },
    ]);
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".pacer")).unwrap();
    std::fs::write(home.path().join(".pacer/token"), "tok").unwrap();
    let ctx = ctx(home.path(), vec![("PACER_PORT", &port.to_string())]);
    let client = Client::connect(&ctx, opts()).unwrap();
    let error = client.call("task.get", json!({})).unwrap_err();
    assert_eq!(error.code, "not_allowed");
    assert_eq!(error.message, "pacer serve: HTTP 401 nope");
    thread.join().unwrap();
}

#[test]
fn local_human_requires_a_clean_interactive_terminal() {
    let clean: HashMap<String, String> = HashMap::new();
    assert!(local_human(&clean, true));
    assert!(!local_human(&clean, false));
    for (key, value) in [
        ("PACER_ROLE", "executor"),
        ("PACER_ROLE", "orchestrator"),
        ("CLAUDECODE", "1"),
        ("CODEX_THREAD_ID", "thread-1"),
        ("CODEX_SANDBOX", "1"),
        ("PACER_PLANNER_SESSION", "codex:abc"),
        ("PACER_RUN_GRANT", "prg_x"),
    ] {
        let env = HashMap::from([(key.into(), value.into())]);
        assert!(!local_human(&env, true), "{key}");
    }
}
