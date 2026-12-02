//! Replay the TypeScript-recorded CLI goldens against the native binary.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const GOLDEN: &str = include_str!("../../../cli/tests/golden/cli/foundation.json");
const DASHBOARD_GOLDEN: &str = include_str!("../../../cli/tests/golden/cli/dashboard.json");
const HOMES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../cli/tests/golden/homes");

#[derive(Debug, serde::Deserialize)]
struct Golden {
    schema: u32,
    cases: Vec<Case>,
}

#[derive(Debug, serde::Deserialize)]
struct Case {
    name: String,
    argv: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    stdin: String,
    home: String,
    service: String,
    #[serde(default)]
    replies: Vec<Reply>,
    #[serde(default)]
    normalize: Vec<(String, String)>,
    expect: Expect,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Reply {
    op: String,
    params: Value,
    result: Option<Value>,
    error: Option<Value>,
    status: Option<u16>,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct Expect {
    code: i32,
    stdout: String,
    stderr: String,
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let target = to.join(&name);
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn normalized(text: &str, rules: &[(String, String)]) -> String {
    rules
        .iter()
        .fold(text.to_owned(), |value, (pattern, replace)| {
            regex::Regex::new(pattern)
                .map(|re| re.replace_all(&value, replace.as_str()).into_owned())
                .unwrap_or(value)
        })
}

fn read_request(stream: &mut std::net::TcpStream) -> Option<(String, String, String)> {
    let mut bytes = Vec::new();
    let mut byte = [0];
    while !bytes.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).ok()? == 0 {
            return None;
        }
        bytes.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&bytes).into_owned();
    let line = head.lines().next()?.to_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    if length > 0 {
        stream.read_exact(&mut body).ok()?;
    }
    Some((line, head, String::from_utf8_lossy(&body).into_owned()))
}

fn respond(stream: &mut std::net::TcpStream, status: u16, headers: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "BAD REQUEST",
        404 => "NOT FOUND",
        500 => "INTERNAL SERVER ERROR",
        _ => "OK",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(replies: Vec<Reply>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let thread_stop = Arc::clone(&stop);
    let thread_calls = Arc::clone(&calls);
    let handle = thread::spawn(move || {
        let fixed: Vec<(String, String)> = replies
            .iter()
            .filter_map(|reply| {
                reply.path.as_ref().map(|path| {
                    (
                        path.clone(),
                        reply.result.clone().unwrap_or_default().to_string(),
                    )
                })
            })
            .collect();
        let ops: Vec<Value> = replies
            .iter()
            .filter(|reply| reply.path.is_none())
            .map(|reply| json!(reply.op))
            .chain(["api.list", "api.describe", "version.get"].map(Value::from))
            .collect();
        // Dashboard cases carry a fixed `/v3/snapshot` route; their TS fake
        // answers hello with the full op catalog, so leave `ops` absent to
        // keep every capability enabled (the controller treats absent ops as
        // "all supported"). Other areas keep the recorded op list.
        let hello = if fixed.is_empty() {
            json!({"protocol":"3.0.0","pacer":"test","ops":ops,"events":[]}).to_string()
        } else {
            json!({"protocol":"3.0.0","pacer":"test","events":[]}).to_string()
        };
        let mut next = 0usize;
        let deadline = Instant::now() + Duration::from_secs(20);
        while !thread_stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS inherits O_NONBLOCK from the listener.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let Some((line, _, body)) = read_request(&mut stream) else {
                        continue;
                    };
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let path = parts.next().unwrap_or_default().to_owned();
                    if method == "GET"
                        && let Some((_, body)) = fixed.iter().find(|(route, _)| route == &path)
                    {
                        respond(&mut stream, 200, "", body);
                        continue;
                    }
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/health") => {
                            respond(&mut stream, 200, "x-pacer: 1\r\n", r#"{"ok":true}"#)
                        }
                        ("GET", "/v3/hello") => respond(&mut stream, 200, "", &hello),
                        ("POST", "/v3/session/exchange") => respond(&mut stream, 404, "", "{}"),
                        ("POST", path) if path.starts_with("/v3/ops/") => {
                            let op = path.trim_start_matches("/v3/ops/").to_owned();
                            let value: Value = serde_json::from_str(&body).unwrap_or_default();
                            let params = value.get("params").cloned().unwrap_or(value);
                            let reply = replies.get(next).cloned();
                            next += 1;
                            if let Some(reply) = reply {
                                thread_calls.lock().unwrap().push((op.clone(), params));
                                if let Some(error) = reply.error {
                                    respond(
                                        &mut stream,
                                        reply.status.unwrap_or(500),
                                        "",
                                        &json!({"error": error}).to_string(),
                                    );
                                } else {
                                    respond(
                                        &mut stream,
                                        200,
                                        "",
                                        &json!({"result": reply.result.unwrap_or_default()})
                                            .to_string(),
                                    );
                                }
                            } else {
                                respond(
                                    &mut stream,
                                    500,
                                    "",
                                    r#"{"error":{"code":"internal","message":"extra call"}}"#,
                                );
                            }
                        }
                        _ => respond(&mut stream, 404, "", "{}"),
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    Server {
        port,
        stop,
        calls,
        handle: Some(handle),
    }
}

fn run_case(case: &Case) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("pacer-home");
    let user = temp.path().join("user");
    copy_tree(&Path::new(HOMES).join(&case.home), &home);
    fs::create_dir_all(&user).unwrap();
    let server = if case.replies.is_empty() {
        None
    } else {
        Some(serve(case.replies.clone()))
    };

    let mut command = Command::new(env!("CARGO_BIN_EXE_pacer"));
    for name in [
        "NO_COLOR",
        "PACER_WORK_GRANT",
        "PACER_RUN_GRANT",
        "PACER_ASSISTANT_GRANT",
        "PACER_API",
        "PACER_PORT",
        "PACER_ROLE",
        "PACER_TASK_ID",
        "PACER_ENFORCEMENT_TOKEN",
        "PACER_ENFORCEMENT_MODE",
        "PACER_PLANNER_SESSION",
        "CLAUDECODE",
        "CODEX_THREAD_ID",
        "CODEX_SANDBOX",
    ] {
        command.env_remove(name);
    }
    command
        .env("HOME", &user)
        .env("PACER_HOME", &home)
        .env("TZ", "Asia/Ho_Chi_Minh")
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_CORE_ARGV", r#"["/nonexistent/pacer-core"]"#);
    // Never let a case without a fake service reach the maintainer's real service.
    // `service: none` is the TypeScript in-process client path.
    if let Some(server) = &server {
        command.env("PACER_PORT", server.port.to_string());
    } else if case.service == "none" || server.is_none() {
        // No replies means no fake service was needed; force the local client
        // so a case never reaches the maintainer's real service.
        command.env("PACER_API", "inprocess");
    }
    for (name, value) in &case.env {
        command.env(name, value);
    }
    let mut child = command
        .args(&case.argv)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(case.stdin.as_bytes()).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let code = output.status.code().unwrap_or(1);
    let out = normalized(&String::from_utf8_lossy(&output.stdout), &case.normalize);
    let err = normalized(&String::from_utf8_lossy(&output.stderr), &case.normalize);
    assert_eq!(
        code, case.expect.code,
        "{}: exit code; stdout={out:?}; stderr={err:?}",
        case.name
    );
    assert_eq!(out, case.expect.stdout, "{}: stdout", case.name);
    assert_eq!(err, case.expect.stderr, "{}: stderr", case.name);
    if let Some(server) = &server {
        let calls = server.calls.lock().unwrap().clone();
        // The recorder falls back to the declared replies when the command
        // makes no calls (a fixed snapshot route means declared, not received).
        let declared = case.replies.iter().any(|reply| reply.path.is_some());
        let expected: Vec<(String, Value)> = if declared {
            Vec::new()
        } else {
            case.replies
                .iter()
                .map(|reply| (reply.op.clone(), reply.params.clone()))
                .collect()
        };
        assert_eq!(calls, expected, "{}: operation sequence", case.name);
    }
}

pub fn run_area(area: &str) {
    let source = if area == "dashboard" {
        DASHBOARD_GOLDEN
    } else {
        GOLDEN
    };
    let golden: Golden = serde_json::from_str(source).unwrap();
    assert_eq!(golden.schema, 1);
    let cases: Vec<&Case> = golden
        .cases
        .iter()
        .filter(|case| area == "foundation" || area == "all" || case.name.starts_with(area))
        .collect();
    assert!(!cases.is_empty(), "no goldens for area {area}");
    for case in cases {
        run_case(case);
    }
}
