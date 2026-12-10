//! Hook commands fail open (command-line design, "Hook commands"): a stalled or failing service, a
//! panic or an internal error prints nothing and exits 0; under a grant they never call the service.
//! A test table with native hook rows stands in until C2 ports the real hooks. The command runs in
//! a child process (this test binary again) so its output and exit code can be observed.
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    env::CliEnv,
    error::CliError,
    roles::RoleSet,
    router::{Invocation, Outcome, Unknown, route},
    table::{Group, HookKind, Verb},
};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

fn hook_call(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = inv.call("version.get", json!({}))?;
    inv.io.line(&format!("hook says {result}"));
    Ok(0)
}
fn hook_panic(_: &mut Invocation<'_>) -> Result<i32, CliError> {
    panic!("a hook that panics");
}
fn hook_print_then_fail(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io.line("half an answer");
    Err(CliError::invalid("internal fault"))
}
fn guard_denies(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    inv.io.line("denied by policy");
    Ok(2)
}

static TABLE: &[Verb] = &[
    Verb::new(&["hook-call"], Group::Meta, "t", RoleSet::PERSON)
        .hook(HookKind::UserPlanner)
        .native(hook_call),
    Verb::new(&["hook-panic"], Group::Meta, "t", RoleSet::PERSON)
        .hook(HookKind::Worker)
        .native(hook_panic),
    Verb::new(&["hook-fail"], Group::Meta, "t", RoleSet::PERSON)
        .hook(HookKind::Worker)
        .native(hook_print_then_fail),
    Verb::new(
        &["guard-fail"],
        Group::Meta,
        "t",
        RoleSet::PERSON.or(RoleSet::EXECUTOR_STRICT),
    )
    .hook(HookKind::Guard)
    .native(hook_print_then_fail),
    Verb::new(
        &["guard-deny"],
        Group::Meta,
        "t",
        RoleSet::PERSON.or(RoleSet::EXECUTOR_STRICT),
    )
    .hook(HookKind::Guard)
    .native(guard_denies),
];

#[test]
fn hook_child() {
    let Ok(raw) = std::env::var("PACER_TEST_ARGS") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&raw).unwrap();
    let env = CliEnv::from_process();
    let code = match route(TABLE, &args, &env, Unknown::Refuse) {
        Outcome::Done(code) => code,
        Outcome::Pass => 99,
    };
    std::process::exit(code);
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

fn run(args: &[&str], port: u16, home: &std::path::Path, extra: &[(&str, &str)]) -> Run {
    let started = Instant::now();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "hook_child", "--nocapture"])
        .env_clear()
        .env("PACER_TEST_ARGS", serde_json::to_string(args).unwrap())
        .env("PACER_PORT", port.to_string())
        .env("PACER_HOME", home)
        .env("HOME", home);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).replace("running 1 test", "");
    Run {
        code: out.status.code().unwrap(),
        stdout: stdout.trim().to_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        elapsed: started.elapsed(),
    }
}

/// A service that answers `/health` and counts every connection. `mode`: "500", "stall" or "ok".
fn service(mode: &'static str) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            seen.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let respond = |stream: &mut std::net::TcpStream,
                               status: u16,
                               extra: &str,
                               body: &str| {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}",
                        body.len()
                    );
                };
                if head.starts_with("GET /health") {
                    return respond(&mut stream, 200, "x-pacer: 1\r\n", "{}");
                }
                match mode {
                    "500" => respond(&mut stream, 500, "", "boom"),
                    "stall" => std::thread::sleep(Duration::from_secs(10)),
                    _ => respond(&mut stream, 200, "", "{\"result\":{\"pacer\":\"1\"}}"),
                }
            });
        }
    });
    (port, count)
}

fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "tok\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

#[test]
fn a_service_error_prints_nothing_and_exits_0() {
    let (port, _) = service("500");
    let dir = home();
    let out = run(&["hook-call"], port, dir.path(), &[]);
    assert_eq!(
        (out.code, out.stdout.as_str(), out.stderr.as_str()),
        (0, "", "")
    );
    let log = std::fs::read_to_string(dir.path().join("logs/hooks.log")).unwrap();
    assert!(log.contains("hook-call"), "{log}");
}

#[test]
fn a_stalled_service_is_cut_off_inside_the_budget() {
    let (port, _) = service("stall");
    let dir = home();
    let out = run(&["hook-call"], port, dir.path(), &[]);
    assert_eq!(
        (out.code, out.stdout.as_str(), out.stderr.as_str()),
        (0, "", "")
    );
    assert!(
        out.elapsed < Duration::from_millis(3500),
        "{:?}",
        out.elapsed
    );
}

#[test]
fn a_working_hook_prints_its_answer() {
    let (port, _) = service("ok");
    let dir = home();
    let out = run(&["hook-call"], port, dir.path(), &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "hook says {\"pacer\":\"1\"}");
}

#[test]
fn a_panic_or_an_error_discards_partial_output() {
    let (port, _) = service("ok");
    let dir = home();
    for verb in ["hook-panic", "hook-fail"] {
        let out = run(&[verb], port, dir.path(), &[]);
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.as_str()),
            (0, "", ""),
            "{verb}"
        );
    }
}

#[test]
fn under_a_grant_a_user_hook_is_silent_and_dispatches_nothing() {
    let (port, count) = service("ok");
    let dir = home();
    for env in [
        ("PACER_WORK_GRANT", "pwg_x"),
        ("PACER_RUN_GRANT", "prg_x"),
        ("PACER_ROLE", "orchestrator"),
    ] {
        // The table's hook is a user-planner hook only for the exact installed forms; this row is not
        // one, so it takes the refusal path. The silent path is covered by the roles tests.
        let out = run(&["hook-call"], port, dir.path(), &[env]);
        assert_eq!(out.code, 2, "{env:?}: {}", out.stderr);
    }
    assert_eq!(count.load(Ordering::SeqCst), 0, "the service was called");
}

#[test]
fn a_guard_denies_with_2_and_fails_closed_only_in_strict_mode() {
    let (port, _) = service("ok");
    let dir = home();
    let denied = run(&["guard-deny"], port, dir.path(), &[]);
    assert_eq!(
        (denied.code, denied.stdout.as_str()),
        (2, "denied by policy")
    );
    let open = run(&["guard-fail"], port, dir.path(), &[]);
    assert_eq!(
        (open.code, open.stdout.as_str(), open.stderr.as_str()),
        (0, "", "")
    );
    let strict = run(
        &["guard-fail"],
        port,
        dir.path(),
        &[
            ("PACER_ENFORCEMENT_MODE", "strict"),
            ("PACER_ENFORCEMENT_TOKEN", "t"),
            ("PACER_ROLE", "executor"),
        ],
    );
    assert_eq!((strict.code, strict.stdout.as_str()), (2, ""));
}
