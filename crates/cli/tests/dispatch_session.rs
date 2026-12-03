#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Output};

fn run_cli_child(args: &[&str], envs: &[(&str, &str)]) -> Output {
    if std::env::var_os("PACER_DISPATCH_CHILD").is_some() {
        let argv = std::iter::once("pacer".to_owned())
            .chain(args.iter().map(|s| (*s).to_owned()))
            .collect();
        std::process::exit(pacer_cli::main(argv));
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "session_dispatch_child_runner", "--nocapture"])
        .env_clear()
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_CORE_ARGV", "[\"/nonexistent/pacer-core\"]")
        .env("PACER_DISPATCH_CHILD", "1")
        .env("PACER_CHILD_ARGS", serde_json::to_string(args).unwrap());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn session_dispatch_child_runner() {
    if std::env::var_os("PACER_DISPATCH_CHILD").is_some() {
        let raw = std::env::var("PACER_CHILD_ARGS").unwrap();
        let args: Vec<String> = serde_json::from_str(&raw).unwrap();
        let mut argv = vec!["pacer".to_owned()];
        argv.extend(args);
        std::process::exit(pacer_cli::main(argv));
    }
}

#[test]
fn session_and_hook_arity_errors_exit_2_with_ts_usage() {
    for (args, expected) in [
        (&["_session"][..], "usage: pacer _session <run-dir>"),
        (
            &["_session", "/a", "/b"][..],
            "usage: pacer _session <run-dir>",
        ),
        (
            &["_session-hook"][..],
            "usage: pacer _session-hook <run-dir>",
        ),
        (
            &["_session-hook", "/a", "/b"][..],
            "usage: pacer _session-hook <run-dir>",
        ),
    ] {
        let out = run_cli_child(args, &[]);
        assert_eq!(out.status.code(), Some(2), "args {args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(expected), "args {args:?}: {err}");
    }
}

#[test]
fn grant_gates_block_forged_session_and_hook_invocations() {
    let assistant = run_cli_child(
        &["_session", "/tmp/run-1"],
        &[
            ("PACER_ASSISTANT_GRANT", "pag_1"),
            ("PACER_ADMISSION_DIR", "/tmp/run-1"),
            ("PACER_ADMISSION_SESSION", "lease-1"),
        ],
    );
    assert_eq!(assistant.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&assistant.stderr)
            .contains("an assistant grant only allows the MCP server")
    );

    let work = run_cli_child(
        &["_session", "/tmp/run-1"],
        &[("PACER_WORK_GRANT", "pwg_1")],
    );
    assert_eq!(work.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&work.stderr)
            .contains("work grants only allow scoped dispatch commands")
    );

    let mismatch_dir = run_cli_child(
        &["_session", "/tmp/run-1"],
        &[
            ("PACER_ROLE", "orchestrator"),
            ("PACER_ADMISSION_DIR", "/tmp/run-2"),
            ("PACER_ADMISSION_SESSION", "lease-1"),
        ],
    );
    assert_eq!(mismatch_dir.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&mismatch_dir.stderr).contains("orchestrator role only allows")
    );

    let hook_missing_token = run_cli_child(
        &["_session-hook", "/tmp/run-1"],
        &[
            ("PACER_WORK_GRANT", "pwg_1"),
            ("PACER_RUN_DIR", "/tmp/run-1"),
        ],
    );
    assert_eq!(hook_missing_token.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&hook_missing_token.stderr)
            .contains("work grants only allow scoped dispatch commands")
    );
}

#[test]
fn sigterm_terminates_session_host_with_143() {
    let base = std::env::temp_dir().join(format!("pacer-cli-term-{}", std::process::id()));
    let home = base.join("home");
    let pacer_home = base.join("pacer");
    let work = base.join("work");
    let dir = pacer_home.join("runs/t-20261203-010203-7777/1");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("session.json"),
        serde_json::to_vec(&serde_json::json!({
            "interactive": false,
            "argv": ["/bin/sh", "-c", "printf 'ALIVE\\n'; sleep 30"],
            "cwd": work,
            "pacerHome": pacer_home
        }))
        .unwrap(),
    )
    .unwrap();

    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "session_dispatch_child_runner", "--nocapture"])
        .env_clear()
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_CORE_ARGV", "[\"/nonexistent/pacer-core\"]")
        .env("PACER_DISPATCH_CHILD", "1")
        .env(
            "PACER_CHILD_ARGS",
            serde_json::to_string(&["_session", dir.to_str().unwrap()]).unwrap(),
        )
        .env("HOME", &home)
        .env("PACER_HOME", &pacer_home)
        .env("PATH", std::env::var("PATH").unwrap_or_default());
    let mut child = cmd.spawn().unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if dir.join("child").is_file()
            && std::fs::read_to_string(dir.join("stdout"))
                .unwrap_or_default()
                .contains("ALIVE")
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(dir.join("child").is_file());

    let kill_status = Command::new("/bin/kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success());

    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(143));
    assert_eq!(std::fs::read_to_string(dir.join("exit")).unwrap(), "143");
    assert!(dir.join("session.ended").is_file());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn pipe_session_exits_zero_immediately_even_while_stdin_stays_open() {
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let base = std::env::temp_dir().join(format!("pacer-cli-pipe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let sock = base.join("relay.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(b"from-socket\n").unwrap();
        stream.flush().unwrap();
        drop(stream);
    });

    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "session_dispatch_child_runner", "--nocapture"])
        .env_clear()
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_CORE_ARGV", "[\"/nonexistent/pacer-core\"]")
        .env("PACER_DISPATCH_CHILD", "1")
        .env(
            "PACER_CHILD_ARGS",
            serde_json::to_string(&["_session", &format!("socket:{}", sock.display())]).unwrap(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().unwrap();
    // Hold stdin open in the parent while the remote socket closes.
    let _held_stdin = child.stdin.take().unwrap();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "pipe_session hung on open stdin after socket EOF"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(0));
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take().unwrap(), &mut out).unwrap();
    let payload = out
        .strip_prefix(b"\nrunning 1 test\n")
        .unwrap_or(out.as_slice());
    assert_eq!(payload, b"from-socket\n");
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}
