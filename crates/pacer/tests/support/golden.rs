//! Replay the TypeScript-recorded CLI goldens against the native binary.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt::Write as FmtWrite,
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
    routes: Vec<Route>,
    #[serde(default, rename = "seedFiles")]
    seed_files: HashMap<String, String>,
    #[serde(default)]
    files: Vec<(String, String)>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    normalize: Vec<(String, String)>,
    #[serde(default, rename = "normalizeParams")]
    normalize_params: Vec<(String, String)>,
    expect: Expect,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Reply {
    op: String,
    params: Value,
    result: Option<Value>,
    error: Option<Value>,
    status: Option<u16>,
    auth: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Route {
    method: String,
    path: String,
    status: Option<u16>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
    auth: Option<String>,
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

fn normalize_value(value: &Value, rules: &[(String, String)]) -> Value {
    if rules.is_empty() {
        return value.clone();
    }
    let text = serde_json::to_string(value).unwrap();
    serde_json::from_str(&normalized(&text, rules)).unwrap()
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
        201 => "CREATED",
        400 => "BAD REQUEST",
        401 => "UNAUTHORIZED",
        403 => "FORBIDDEN",
        404 => "NOT FOUND",
        500 => "INTERNAL SERVER ERROR",
        _ => "OK",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn respond_route(stream: &mut std::net::TcpStream, route: &Route) {
    let content_type = route
        .headers
        .as_ref()
        .and_then(|headers| headers.get("content-type"))
        .map(String::as_str)
        .unwrap_or("application/json");
    let mut headers = format!("content-type: {content_type}\r\n");
    if let Some(extra) = &route.headers {
        for (name, value) in extra {
            if !name.eq_ignore_ascii_case("content-type") {
                let _ = FmtWrite::write_fmt(&mut headers, format_args!("{name}: {value}\r\n"));
            }
        }
    }
    respond(
        stream,
        route.status.unwrap_or(200),
        &headers,
        route.body.as_deref().unwrap_or("{}"),
    );
}

struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<(String, Value, Option<String>)>>>,
    route_calls: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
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

fn serve(replies: Vec<Reply>, routes: Vec<Route>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let route_calls = Arc::new(Mutex::new(Vec::new()));
    let thread_stop = Arc::clone(&stop);
    let thread_calls = Arc::clone(&calls);
    let thread_routes = Arc::clone(&route_calls);
    let handle = thread::spawn(move || {
        let ops: Vec<Value> = replies
            .iter()
            .map(|reply| json!(reply.op))
            .chain(["api.list", "api.describe", "version.get"].map(Value::from))
            .collect();
        let hello = json!({"protocol":"3.0.0","pacer":"test","ops":ops,"events":[]}).to_string();
        let mut next = 0usize;
        let mut route_next = 0usize;
        let deadline = Instant::now() + Duration::from_secs(20);
        while !thread_stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS inherits O_NONBLOCK from the listener.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let Some((line, head, body)) = read_request(&mut stream) else {
                        continue;
                    };
                    let auth = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                        .map(|(_, value)| value.trim().to_owned());
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let path = parts.next().unwrap_or_default().to_owned();
                    let pathname = path.split('?').next().unwrap_or(&path).to_owned();
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/health") => respond(
                            &mut stream,
                            200,
                            "x-pacer: 1\r\ncontent-type: application/json\r\n",
                            r#"{"ok":true}"#,
                        ),
                        ("GET", "/v3/hello") => respond(
                            &mut stream,
                            200,
                            "content-type: application/json\r\n",
                            &hello,
                        ),
                        ("POST", "/v3/session/exchange") => {
                            respond(&mut stream, 404, "content-type: application/json\r\n", "{}")
                        }
                        ("POST", path) if path.starts_with("/v3/ops/") => {
                            let op = path.trim_start_matches("/v3/ops/").to_owned();
                            let value: Value = serde_json::from_str(&body).unwrap_or_default();
                            let params = value.get("params").cloned().unwrap_or(value);
                            let reply = replies.get(next).cloned();
                            next += 1;
                            if let Some(reply) = reply {
                                thread_calls
                                    .lock()
                                    .unwrap()
                                    .push((op.clone(), params, auth));
                                if let Some(error) = reply.error {
                                    respond(
                                        &mut stream,
                                        reply.status.unwrap_or(500),
                                        "content-type: application/json\r\n",
                                        &json!({"error": error}).to_string(),
                                    );
                                } else {
                                    respond(
                                        &mut stream,
                                        200,
                                        "content-type: application/json\r\n",
                                        &json!({"result": reply.result.unwrap_or_default()})
                                            .to_string(),
                                    );
                                }
                            } else {
                                respond(
                                    &mut stream,
                                    500,
                                    "content-type: application/json\r\n",
                                    r#"{"error":{"code":"internal","message":"extra call"}}"#,
                                );
                            }
                        }
                        (_, _)
                            if pathname == "/v3/attachments"
                                || pathname.starts_with("/v3/attachments/") =>
                        {
                            let expected = routes.get(route_next).cloned();
                            route_next += 1;
                            if let Some(route) = expected {
                                thread_routes.lock().unwrap().push((
                                    method.clone(),
                                    pathname.clone(),
                                    auth,
                                ));
                                respond_route(&mut stream, &route);
                            } else {
                                respond(
                                    &mut stream,
                                    404,
                                    "content-type: application/json\r\n",
                                    r#"{"error":{"code":"internal","message":"no replay route"}}"#,
                                );
                            }
                        }
                        _ => respond(&mut stream, 404, "content-type: application/json\r\n", "{}"),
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
        route_calls,
        handle: Some(handle),
    }
}

fn run_case(case: &Case) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("pacer-home");
    let user = temp.path().join("user");
    copy_tree(&Path::new(HOMES).join(&case.home), &home);
    // Replace {{PACER_HOME}} placeholder in all files under the copied home
    for entry in walkdir::WalkDir::new(&home) {
        let entry = entry.unwrap();
        if entry.file_type().is_file() {
            let path = entry.path();
            if let Ok(content) = fs::read_to_string(path) {
                if content.contains("{{PACER_HOME}}") {
                    let replaced = content.replace("{{PACER_HOME}}", &home.to_string_lossy());
                    fs::write(path, replaced).unwrap();
                }
            }
        }
    }
    fs::create_dir_all(&user).unwrap();
    for (rel, content) in &case.seed_files {
        let target = home.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&target, content).unwrap();
    }
    let server = if case.replies.is_empty() && case.routes.is_empty() {
        None
    } else {
        Some(serve(case.replies.clone(), case.routes.clone()))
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
        let resolved = value.replace("{{PACER_HOME}}", &home.to_string_lossy());
        command.env(name, resolved);
    }
    if case.cwd.as_deref() == Some("home") {
        command.current_dir(&home);
    }
    let argv: Vec<String> = case
        .argv
        .iter()
        .map(|arg| arg.replace("{{PACER_HOME}}", &home.to_string_lossy()))
        .collect();
    let mut child = command
        .args(&argv)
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
        let calls: Vec<(String, Value, Option<String>)> = server
            .calls
            .lock()
            .unwrap()
            .clone()
            .into_iter()
            .map(|(op, params, auth)| (op, normalize_value(&params, &case.normalize_params), auth))
            .collect();
        let expected: Vec<(String, Value)> = case
            .replies
            .iter()
            .map(|reply| {
                (
                    reply.op.clone(),
                    normalize_value(&reply.params, &case.normalize_params),
                )
            })
            .collect();
        let actual: Vec<(String, Value)> = calls
            .iter()
            .map(|(op, params, _)| (op.clone(), params.clone()))
            .collect();
        assert_eq!(actual, expected, "{}: operation sequence", case.name);
        for (call, reply) in calls.iter().zip(case.replies.iter()) {
            if let Some(auth) = &reply.auth {
                assert_eq!(
                    call.2.as_deref(),
                    Some(auth.as_str()),
                    "{}: authorization",
                    case.name
                );
            }
        }
        let route_calls = server.route_calls.lock().unwrap().clone();
        let expected_routes: Vec<(String, String)> = case
            .routes
            .iter()
            .map(|route| (route.method.clone(), route.path.clone()))
            .collect();
        let actual_routes: Vec<(String, String)> = route_calls
            .iter()
            .map(|(method, path, _)| (method.clone(), path.clone()))
            .collect();
        assert_eq!(
            actual_routes, expected_routes,
            "{}: route sequence",
            case.name
        );
        for (call, route) in route_calls.iter().zip(case.routes.iter()) {
            if let Some(auth) = &route.auth {
                assert_eq!(
                    call.2.as_deref(),
                    Some(auth.as_str()),
                    "{}: route authorization",
                    case.name
                );
            }
        }
    }
    for (rel, expected) in &case.files {
        let target = home.join(rel);
        let actual = match fs::read(&target) {
            Ok(bytes) => normalized(
                &String::from_utf8_lossy(&bytes),
                &case.normalize,
            ),
            Err(_) => String::new(),
        };
        assert_eq!(&actual, expected, "{}: file after run {}", case.name, rel);
    }
}

pub fn run_area(area: &str, golden_text: &str) {
    let golden: Golden = serde_json::from_str(golden_text).unwrap();
    assert_eq!(golden.schema, 1);
    assert!(!golden.cases.is_empty(), "no goldens for area {area}");
    for case in &golden.cases {
        run_case(case);
    }
}
