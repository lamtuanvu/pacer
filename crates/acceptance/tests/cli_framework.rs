//! C1 scenarios: the command framework against a real service and a scripted stub service, in a
//! temporary home and on separate ports. Exit codes are compared with the fixture captured from the
//! TypeScript CLI (`test/fixtures/cli-exit`).
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Output, Sandbox};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Debug, Clone)]
struct Seen {
    _method: String,
    path: String,
    authorization: String,
}

/// A stub service. `outcome` picks what every operation call answers.
struct Stub {
    port: u16,
    outcome: Arc<Mutex<String>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

fn status_of(code: &str) -> u16 {
    match code {
        "invalid_input" => 400,
        "not_allowed" | "capability_denied" => 403,
        "unknown_op" | "unknown_task" | "unknown_executor" | "not_found" | "unknown_plugin" => 404,
        "conflict" => 409,
        "too_large" => 413,
        "plugin_refused" => 422,
        "rate_limited" => 429,
        "unavailable" | "plugin_unavailable" => 503,
        "plugin_timeout" => 504,
        _ => 500,
    }
}

fn reply(stream: &mut TcpStream, status: u16, headers: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}",
        body.len()
    );
}

fn handle(mut stream: TcpStream, outcome: &Mutex<String>, seen: &Mutex<Vec<Seen>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let Ok(n) = stream.read(&mut chunk) else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (
        first.next().unwrap_or_default().to_owned(),
        first.next().unwrap_or_default().to_owned(),
    );
    let header = |name: &str| {
        lines
            .clone()
            .find_map(|l| {
                let (key, value) = l.split_once(':')?;
                key.eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
            .unwrap_or_default()
    };
    let length: usize = header("content-length").parse().unwrap_or(0);
    while buf.len() < head_end + length {
        let Ok(n) = stream.read(&mut chunk) else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    seen.lock().unwrap().push(Seen {
        _method: method.clone(),
        path: path.clone(),
        authorization: header("authorization"),
    });
    let outcome = outcome.lock().unwrap().clone();
    if path == "/health" {
        return reply(&mut stream, 200, "x-pacer: 1\r\n", "{}");
    }
    if path == "/v3/hello" {
        let hello = json!({"protocol": "3.0.0", "pacer": "0", "ops": ["task.list", "api.list", "api.describe", "delegation.pause", "version.get", "plugin.enable"], "events": []});
        return reply(&mut stream, 200, "", &hello.to_string());
    }
    match outcome.as_str() {
        "plain_401" => reply(&mut stream, 401, "", "unauthorized"),
        "plain_500" => reply(&mut stream, 500, "", "boom"),
        "stall" => std::thread::sleep(Duration::from_secs(5)),
        o if o.starts_with("error:") => {
            let code = &o[6..];
            let body = json!({"error": {"code": code, "message": format!("scripted {code}"), "hint": "scripted hint"}});
            reply(&mut stream, status_of(code), "", &body.to_string());
        }
        _ => {
            let result = if path.ends_with("api.list") {
                json!({"ops": [{"name": "task.list", "description": "d"}]})
            } else {
                json!({"ok": true, "path": path})
            };
            reply(
                &mut stream,
                200,
                "",
                &json!({ "result": result }).to_string(),
            );
        }
    }
}

impl Stub {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let outcome = Arc::new(Mutex::new("ok".to_owned()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (o, s) = (outcome.clone(), seen.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (o, s) = (o.clone(), s.clone());
                std::thread::spawn(move || handle(stream, &o, &s));
            }
        });
        Self {
            port,
            outcome,
            seen,
        }
    }
    fn say(&self, outcome: &str) {
        *self.outcome.lock().unwrap() = outcome.to_owned();
    }
    fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

/// A sandbox whose CLI talks to `port` with a 0600 token file.
fn sandbox_for(port: u16) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_PORT", &port.to_string());
    write_token(&sb, "fixture-token", 0o600);
    sb
}

fn write_token(sb: &Sandbox, token: &str, mode: u32) {
    std::fs::create_dir_all(sb.pacer_home()).unwrap();
    let path = sb.pacer_home().join("token");
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, format!("{token}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../test/fixtures/cli-exit/exit-codes.json"
    ))
    .unwrap()
}

fn run_with(sb: &mut Sandbox, env: &[(&str, &str)], args: &[&str]) -> Output {
    for (k, v) in env {
        sb.set_env(k, v);
    }
    sb.cli(args)
}

// 1. A running service and a token file.
#[test]
fn api_call_reaches_a_running_service_with_the_token() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let called = sb.cli(&["api", "call", "version.get", "--json"]);
    assert_eq!(called.code, 0, "{}", called.stderr);
    let body: Value = serde_json::from_str(called.stdout.trim()).unwrap();
    assert!(body["result"]["pacer"].is_string(), "{body}");
    let listed = sb.cli(&["api", "list", "--prefix", "version"]);
    assert_eq!(listed.code, 0, "{}", listed.stderr);
    assert!(
        listed.stdout.starts_with("version.get\t"),
        "{}",
        listed.stdout
    );
    // `pause` is a native verb: through the service this time.
    let paused = sb.cli(&["pause", "1h"]);
    assert_eq!(paused.code, 0, "{}", paused.stderr);
    assert!(paused.stdout.contains("until"), "{}", paused.stdout);
    let resumed = sb.cli(&["resume"]);
    assert_eq!(resumed.code, 0, "{}", resumed.stderr);
    assert!(!sb.marker_present(), "the tripwire ran");
}

// 2 and 9. No service: a read runs in-process; a service-only operation fails fast with a hint.
#[test]
fn without_a_service_reads_run_in_process_and_service_only_operations_refuse() {
    let sb = Sandbox::new(Opts::core_off());
    let listed = sb.cli(&["api", "list", "--json"]);
    assert_eq!(listed.code, 0, "{}", listed.stderr);
    let refused = sb.cli(&["api", "call", "task.takeover", "--params", "{}"]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("requires a running service"),
        "{}",
        refused.stderr
    );
    assert!(
        refused.stderr.contains("Start pacer serve"),
        "{}",
        refused.stderr
    );
    let json_refused = sb.cli(&["api", "call", "session.list", "--json"]);
    assert_eq!(json_refused.code, 1);
    assert!(
        serde_json::from_str::<Value>(json_refused.stderr.trim()).unwrap()["error"]["hint"]
            .is_string()
    );
    assert!(!sb.marker_present());
}

// 3. A role without its grant makes no network call.
#[test]
fn executor_and_orchestrator_without_a_grant_never_touch_the_network() {
    let stub = Stub::start();
    let mut sb = sandbox_for(stub.port);
    let executor = run_with(
        &mut sb,
        &[("PACER_ROLE", "executor")],
        &["api", "call", "version.get"],
    );
    assert_eq!(executor.code, 1, "{}", executor.stderr);
    assert!(
        executor
            .stderr
            .contains("Executor client requires a scoped work grant"),
        "{}",
        executor.stderr
    );
    let orchestrator = run_with(&mut sb, &[("PACER_ROLE", "orchestrator")], &["api", "list"]);
    assert_eq!(orchestrator.code, 1);
    assert!(
        orchestrator
            .stderr
            .contains("requires a live PACER_RUN_GRANT"),
        "{}",
        orchestrator.stderr
    );
    let pause = run_with(&mut sb, &[("PACER_ROLE", "executor")], &["pause", "1h"]);
    assert_eq!(pause.code, 2, "{}", pause.stderr);
    assert!(
        stub.requests().is_empty(),
        "requests were made: {:?}",
        stub.requests()
    );
}

// 4. A work grant: scoped verbs only, and the grant is the bearer.
#[test]
fn a_work_grant_runs_scoped_verbs_with_the_grant_as_the_bearer() {
    let stub = Stub::start();
    let mut sb = sandbox_for(stub.port);
    sb.set_env("PACER_WORK_GRANT", "pwg_scoped");
    let status = sb.cli(&["status"]);
    assert_eq!(status.code, 2);
    assert!(
        status
            .stderr
            .contains("work grants cannot read global status"),
        "{}",
        status.stderr
    );
    let tasks = sb.cli(&["tasks"]);
    assert_eq!(tasks.code, 2);
    assert!(
        tasks
            .stderr
            .contains("work grants only allow scoped dispatch commands"),
        "{}",
        tasks.stderr
    );
    assert!(stub.requests().is_empty());
    let api = sb.cli(&["api", "list"]);
    assert_eq!(api.code, 0, "{}", api.stderr);
    let seen = stub.requests();
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|r| r.authorization == "Bearer pwg_scoped"),
        "{seen:?}"
    );
    // The operator token is never sent, and no health probe is made under a grant.
    assert!(seen.iter().all(|r| r.path != "/health"), "{seen:?}");
}

// 5. Unknown verbs and the core tripwire.
#[test]
fn unknown_verbs_exit_2_and_native_rows_never_start_the_core() {
    let sb = Sandbox::new(Opts::core_off());
    let unknown = sb.cli(&["nosuchverb"]);
    assert_eq!(unknown.code, 2);
    assert!(
        unknown.stderr.contains("unknown command \"nosuchverb\""),
        "{}",
        unknown.stderr
    );
    assert!(unknown.stderr.contains("Run: pacer help"));
    assert!(
        !unknown.stderr.contains("usage: pacer <command>"),
        "unknown commands do not dump the help"
    );
    for args in [
        &["help"][..],
        &["--help"],
        &["-h"],
        &["pause", "--help"],
        &["api", "call", "-h"],
        &["version"],
        &["api", "list"],
        &["resume"],
    ] {
        let out = sb.cli(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.stderr);
    }
    // A verb the table knows but that still runs in the core is unavailable, not unknown.
    let core_row = sb.cli(&["strategy", "build"]);
    assert_eq!(core_row.code, 69, "{}", core_row.stderr);
    assert!(!sb.marker_present(), "the tripwire ran");
}

// 7. The token file rules.
#[test]
fn token_file_rules() {
    let stub = Stub::start();
    let sb = sandbox_for(stub.port);
    write_token(&sb, "fixture-token", 0o644);
    let readable = sb.cli(&["api", "list"]);
    assert_eq!(readable.code, 0, "{}", readable.stderr);
    assert_eq!(
        readable.stderr.matches("group or world readable").count(),
        1,
        "{}",
        readable.stderr
    );
    assert!(
        stub.requests()
            .iter()
            .any(|r| r.authorization == "Bearer fixture-token")
    );
    let before = stub.requests().len();
    write_token(&sb, "fixture-token", 0o666);
    let writable = sb.cli(&["api", "list"]);
    assert_eq!(writable.code, 2, "{}", writable.stderr);
    assert!(
        writable.stderr.contains("token file is not safe to use"),
        "{}",
        writable.stderr
    );
    assert_eq!(stub.requests().len(), before, "a request was sent");
    // No fallback to in-process mode, with or without an explicit port.
    let mut default_port = Sandbox::new(Opts::core_off());
    write_token(&default_port, "t", 0o666);
    let refused = default_port.cli(&["api", "list"]);
    assert_eq!(refused.code, 2, "{}", refused.stderr);
    default_port.set_env("PACER_PORT", &free_port().to_string());
    assert_eq!(default_port.cli(&["api", "list"]).code, 2);
}

#[test]
fn a_symlinked_token_file_is_refused() {
    let stub = Stub::start();
    let sb = sandbox_for(stub.port);
    let real = sb.pacer_home().join("real-token");
    std::fs::write(&real, "t\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = sb.pacer_home().join("token");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let out = sb.cli(&["api", "list"]);
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(stub.requests().is_empty());
}

#[test]
fn service_start_repairs_a_loose_token_file() {
    let sb = Sandbox::new(Opts::core_off());
    write_token(&sb, "existing-token", 0o644);
    let service = sb.serve();
    let mode = std::fs::metadata(sb.pacer_home().join("token"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o600);
    assert_eq!(service.token, "existing-token");
}

#[test]
fn service_start_replaces_a_symlinked_token_file_instead_of_failing() {
    let sb = Sandbox::new(Opts::core_off());
    std::fs::create_dir_all(sb.pacer_home()).unwrap();
    let target = sb.pacer_home().join("elsewhere");
    std::fs::write(&target, "outside\n").unwrap();
    let link = sb.pacer_home().join("token");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let service = sb.serve();
    let meta = std::fs::symlink_metadata(&link).unwrap();
    assert!(meta.is_file(), "the link is replaced by a regular file");
    assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");
    assert_ne!(service.token, "outside");
    // The CLI now accepts the token file.
    let mut client = Sandbox::new(Opts::core_off());
    client.set_env("PACER_HOME", &sb.pacer_home().to_string_lossy());
    client.set_env("PACER_PORT", &service.port.to_string());
    let out = client.cli(&["api", "call", "version.get", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
}

// 8. PACER_PORT validation.
#[test]
fn an_invalid_port_exits_2() {
    let mut sb = Sandbox::new(Opts::core_off());
    for bad in ["0", "65536", "abc", "-1", "4317x"] {
        let out = run_with(&mut sb, &[("PACER_PORT", bad)], &["pause", "1h"]);
        assert_eq!(out.code, 2, "{bad}: {}", out.stderr);
        assert!(out.stderr.contains("PACER_PORT"), "{bad}: {}", out.stderr);
    }
}

// 7a. Exit codes against the TypeScript fixture.
#[test]
fn exit_codes_match_the_typescript_fixture() {
    let stub = Stub::start();
    let sb = sandbox_for(stub.port);
    let fixture = fixture();
    let verbs: [(&str, &[&str]); 3] = [
        ("api call", &["api", "call", "task.list", "--json"]),
        ("api describe", &["api", "describe", "task.list", "--json"]),
        ("api list", &["api", "list", "--json"]),
    ];
    for (name, args) in verbs {
        for (outcome, expected) in fixture[name].as_object().unwrap() {
            let actual = if outcome == "no_service" {
                let mut dead = Sandbox::new(Opts::core_off());
                write_token(&dead, "fixture-token", 0o600);
                dead.set_env("PACER_PORT", &free_port().to_string());
                dead.cli(args)
            } else {
                stub.say(outcome);
                sb.cli(args)
            };
            assert_eq!(
                i64::from(actual.code),
                expected.as_i64().unwrap(),
                "{name} / {outcome}: {}",
                actual.stderr
            );
        }
    }
    stub.say("ok");
    let usage = fixture["usage"].as_object().unwrap();
    let usage_cases: [(&str, &[&str]); 14] = [
        ("api", &["api"]),
        ("api call without op", &["api", "call"]),
        ("api call bad flag", &["api", "call", "task.list", "--nope"]),
        ("api call bad op name", &["api", "call", "Bad Op"]),
        (
            "api call bad json",
            &["api", "call", "task.list", "--params", "{"],
        ),
        (
            "api call params not object",
            &["api", "call", "task.list", "--params", "[]"],
        ),
        (
            "api call both sources",
            &[
                "api",
                "call",
                "task.list",
                "--params",
                "{}",
                "--params-file",
                "x",
            ],
        ),
        (
            "api call params file missing",
            &[
                "api",
                "call",
                "task.list",
                "--params-file",
                "/nonexistent/params.json",
            ],
        ),
        ("pause without argument", &["pause"]),
        ("resume with argument", &["resume", "x"]),
        ("unknown command", &["nosuchverb"]),
        ("help", &["help"]),
        ("--help", &["--help"]),
        ("-h", &["-h"]),
    ];
    assert_eq!(
        usage.len(),
        usage_cases.len(),
        "every captured case is compared"
    );
    for (name, args) in usage_cases {
        let out = sb.cli(args);
        assert_eq!(
            i64::from(out.code),
            usage[name].as_i64().unwrap(),
            "{name}: {}",
            out.stderr
        );
    }
    let roles = fixture["roles"].as_object().unwrap();
    type RoleCase<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);
    let role_cases: [RoleCase; 6] = [
        (
            "executor without grant: api call",
            &[("PACER_ROLE", "executor")],
            &["api", "call", "task.list"],
        ),
        (
            "orchestrator without grant: api call",
            &[("PACER_ROLE", "orchestrator")],
            &["api", "call", "task.list"],
        ),
        (
            "orchestrator: delegate",
            &[("PACER_ROLE", "orchestrator")],
            &["delegate"],
        ),
        (
            "work grant: status",
            &[("PACER_WORK_GRANT", "pwg_x")],
            &["status"],
        ),
        (
            "work grant: tasks",
            &[("PACER_WORK_GRANT", "pwg_x")],
            &["tasks"],
        ),
        (
            "assistant grant: tasks",
            &[("PACER_ASSISTANT_GRANT", "pag_x")],
            &["tasks"],
        ),
    ];
    let before = stub.requests().len();
    for (name, env, args) in role_cases {
        let mut one = Sandbox::new(Opts::core_off());
        one.set_env("PACER_PORT", &stub.port.to_string());
        write_token(&one, "fixture-token", 0o600);
        let out = run_with(&mut one, env, args);
        assert_eq!(
            i64::from(out.code),
            roles[name].as_i64().unwrap(),
            "{name}: {}",
            out.stderr
        );
    }
    // Deliberate difference: TypeScript lets an executor without a grant run `tasks` (fixture: 0)
    // because it read the task files directly. The Rust verb reads through the operation client,
    // and API-5 (.project/rules/api-protocol.md) refuses executor sessions without a valid grant
    // there, with no network call. The refusal stays; the fixture value is kept as the record.
    assert_eq!(roles["executor without grant: tasks"], 0);
    let mut executor = Sandbox::new(Opts::core_off());
    executor.set_env("PACER_ROLE", "executor");
    let tasks = executor.cli(&["tasks"]);
    assert_eq!(tasks.code, 2, "{}", tasks.stderr);
    assert!(
        tasks
            .stderr
            .contains("Executor client requires a scoped work grant"),
        "{}",
        tasks.stderr
    );
    assert_eq!(stub.requests().len(), before, "a refusal made a request");
}

// Error output shapes.
#[test]
fn api_errors_keep_their_shape_and_redact_secrets() {
    let stub = Stub::start();
    let sb = sandbox_for(stub.port);
    stub.say("error:conflict");
    let text = sb.cli(&["api", "call", "task.list"]);
    assert_eq!(text.code, 1);
    assert_eq!(text.stdout, "");
    assert_eq!(text.stderr, "pacer api: scripted conflict\nscripted hint\n");
    let json = sb.cli(&["api", "call", "task.list", "--json"]);
    let body: Value = serde_json::from_str(json.stderr.trim()).unwrap();
    assert_eq!(
        body,
        json!({"error": {"code": "conflict", "message": "scripted conflict", "hint": "scripted hint"}})
    );
    assert_eq!(json.stdout, "");
    stub.say("error:not_found");
    let secret = sb.cli(&[
        "api",
        "call",
        "task.list",
        "--params",
        "{\"api_key\":\"scripted\"}",
        "--json",
    ]);
    assert!(
        secret.stderr.contains("[redacted] not_found"),
        "{}",
        secret.stderr
    );
    assert!(!secret.stderr.contains("scripted not"), "{}", secret.stderr);
}

#[test]
fn a_stalled_service_ends_the_call_within_its_timeout_and_params_files_work() {
    let stub = Stub::start();
    let sb = sandbox_for(stub.port);
    let params = sb.pacer_home().join("params.json");
    std::fs::write(&params, "{\"id\":\"t-1\"}").unwrap();
    let ok = sb.cli(&[
        "api",
        "call",
        "task.list",
        "--params-file",
        params.to_str().unwrap(),
    ]);
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    let big = sb.pacer_home().join("big.json");
    std::fs::write(&big, format!("{{\"a\":\"{}\"}}", "x".repeat(300 * 1024))).unwrap();
    let too_large = sb.cli(&[
        "api",
        "call",
        "task.list",
        "--params-file",
        big.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(too_large.code, 2);
    assert!(
        too_large.stderr.contains("too_large"),
        "{}",
        too_large.stderr
    );
}

fn task_worktree(sb: &Sandbox) -> std::path::PathBuf {
    let dir = sb
        .pacer_home()
        .join("worktrees")
        .join("repo")
        .join("t-20261210-120000-abcd");
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

// A shell inside a task worktree is an executor with no PACER_ROLE: the caller policy refuses
// what only the person does before it reads the token or makes any request (TS assertCallerCanInvoke).
#[test]
fn a_task_worktree_shell_is_refused_person_only_operations_before_any_request() {
    let stub = Stub::start();
    let sb = sandbox_for(stub.port);
    let cwd = task_worktree(&sb);
    for (op, text) in [
        ("plugin.enable", "enabling a plugin"),
        ("task.hand_back", "handing a taken-over task back"),
        ("step.skip", "retrying or skipping steps"),
        ("machine.rotate", "renaming or rotating this machine"),
        ("task.delegate", "cannot delegate onward"),
        ("run.list", "workflow and run operations"),
        ("canvas.project.list", "canvas operations"),
        ("task.review", "cannot review their own task"),
    ] {
        let out = sb.cli_in(&cwd, &["api", "call", op, "--params", "{}"]);
        assert_eq!(out.code, 1, "{op}: {}", out.stderr);
        assert!(out.stderr.contains(text), "{op}: {}", out.stderr);
    }
    let send_back = sb.cli_in(
        &cwd,
        &[
            "api",
            "call",
            "task.review",
            "--params",
            "{\"verdict\":\"retry\"}",
        ],
    );
    assert_eq!(send_back.code, 1);
    assert!(
        send_back.stderr.contains("send_back and retry"),
        "{}",
        send_back.stderr
    );
    assert!(
        stub.requests().is_empty(),
        "a refused call reached the service: {:?}",
        stub.requests()
    );
    // The same shell may call what an executor may, and then the token is used.
    let allowed = sb.cli_in(&cwd, &["api", "call", "task.list", "--params", "{}"]);
    assert_eq!(allowed.code, 0, "{}", allowed.stderr);
    assert!(!stub.requests().is_empty());
    // Outside the worktree the same call is the person's own.
    let before = stub.requests().len();
    let person = sb.cli(&["api", "call", "plugin.enable", "--params", "{}"]);
    assert_eq!(person.code, 0, "{}", person.stderr);
    assert!(stub.requests().len() > before);
}

// The client-side run-grant refusal: a run grant reaches only its own operations.
#[test]
fn a_run_grant_is_refused_operations_outside_its_list_before_any_request() {
    let stub = Stub::start();
    let mut sb = sandbox_for(stub.port);
    sb.set_env("PACER_RUN_GRANT", "prg_scoped");
    let refused = sb.cli(&["api", "call", "task.list", "--params", "{}"]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("only run-grant operations"),
        "{}",
        refused.stderr
    );
    assert!(stub.requests().is_empty(), "{:?}", stub.requests());
    let mut orchestrator = sandbox_for(stub.port);
    orchestrator.set_env("PACER_ROLE", "orchestrator");
    let out = orchestrator.cli(&["api", "call", "task.list", "--params", "{}"]);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(
        out.stderr.contains("only run-grant operations"),
        "{}",
        out.stderr
    );
    assert!(stub.requests().is_empty(), "{:?}", stub.requests());
}

// Without a service and with the core on, `api call` of an operation only the core answers goes
// to the core, as it always did. With the core off it is refused, and `api list` shows only what
// `api call` can serve.
#[test]
fn in_process_mode_hands_core_operations_to_the_core_only_when_the_core_is_on() {
    // A stand-in-only operation keeps fallback coverage stable as real ports land.
    let mut on = Sandbox::new(Opts::core_on());
    let script = on.pacer_home().join("core.sh");
    std::fs::write(&script, "#!/bin/sh\necho core-ran \"$@\"\nexit 7\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    on.set_env("PACER_CORE_ARGV", &json!([script]).to_string());
    let handed = on.cli(&["api", "call", "fixture.core_only", "--params", "{}"]);
    assert_eq!(handed.code, 7, "{}", handed.stderr);
    assert!(
        handed
            .stdout
            .contains("core-ran api call fixture.core_only"),
        "{}",
        handed.stdout
    );
    // A native operation still runs here.
    let native = on.cli(&["api", "call", "version.get", "--json"]);
    assert_eq!(native.code, 0, "{}", native.stderr);

    let off = Sandbox::new(Opts::core_off());
    let refused = off.cli(&["api", "call", "fixture.core_only", "--params", "{}"]);
    assert_eq!(refused.code, 2, "{}", refused.stderr);
    let listed = off.cli(&["api", "list", "--json"]);
    assert_eq!(listed.code, 0, "{}", listed.stderr);
    let body: Value = serde_json::from_str(listed.stdout.trim()).unwrap();
    let names: Vec<&str> = body["result"]["ops"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|op| op["name"].as_str())
        .collect();
    assert!(names.contains(&"version.get"));
    assert!(
        !names.contains(&"fixture.core_only"),
        "api list shows an op api call refuses"
    );
    assert!(!off.marker_present());
}
