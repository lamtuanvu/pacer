//! Transcribed from `test/dashboard-cli.test.ts` and
//! `test/dashboard-notifier.test.ts`, plus a PTY smoke test of the real binary.
#![allow(clippy::unwrap_used)]

use super::*;
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

fn s(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| (*v).to_string()).collect()
}

#[test]
fn parse_args_matches_the_typescript_port() {
    assert_eq!(
        parse_args(&[]).unwrap(),
        Options {
            plain: false,
            once: false,
            screen: "home".into(),
            width: None
        }
    );
    assert!(parse_args(&s(&["--plain"])).unwrap().plain);
    assert_eq!(
        parse_args(&s(&["--once", "--screen", "review", "--width", "80"])).unwrap(),
        Options {
            plain: false,
            once: true,
            screen: "review".into(),
            width: Some(80)
        }
    );
    for args in [
        s(&["--bad"]),
        s(&["--screen", "review"]),
        s(&["--once", "--screen", "nope"]),
        s(&["--once", "--width", "10"]),
        s(&["extra"]),
        s(&["--once", "--width", "39"]),
    ] {
        assert_eq!(parse_args(&args), Err(USAGE.to_string()), "{args:?}");
    }
}

#[test]
fn trim_frame_drops_the_empty_body_and_keeps_the_footer() {
    let frame = [
        "top", "strip", "rule", "body", "", "", "rule", "message", "keys",
    ]
    .join("\n");
    assert_eq!(
        trim_frame(&frame),
        ["top", "strip", "rule", "body", "rule", "message", "keys"].join("\n")
    );
}

#[test]
fn should_present_notify_follows_recipients_then_the_legacy_client_id() {
    let mine = "client-mine";
    let body = json!({ "title": "Ready", "body": "Detail" });
    let with = |recipients: Value, id: &str| {
        let mut value = body.clone();
        value["recipients"] = recipients;
        value["client_id"] = json!(id);
        value
    };
    assert!(super::notifier::should_present_notify(
        &with(json!([mine, "other"]), "primary"),
        mine
    ));
    assert!(!super::notifier::should_present_notify(
        &with(json!(["other"]), mine),
        mine
    ));
    assert!(!super::notifier::should_present_notify(
        &with(json!([]), mine),
        mine
    ));
    assert!(!super::notifier::should_present_notify(
        &with(json!("mine"), mine),
        mine
    ));
    assert!(!super::notifier::should_present_notify(
        &with(Value::Null, "other"),
        mine
    ));
    let mut legacy = body.clone();
    legacy["client_id"] = json!(mine);
    assert!(super::notifier::should_present_notify(&legacy, mine));
    assert!(!super::notifier::should_present_notify(&legacy, ""));
    assert!(!super::notifier::should_present_notify(&Value::Null, mine));
    assert!(!super::notifier::should_present_notify(
        &json!("notify"),
        mine
    ));
}

#[test]
fn terminal_notify_line_is_one_visible_line() {
    use super::notifier::terminal_notify_line;
    assert_eq!(
        terminal_notify_line(&json!({"title":"Ready","body":"Detail\nnext"})),
        "Ready: Detailnext"
    );
    assert_eq!(terminal_notify_line(&json!({"title":"Ready"})), "Ready");
    assert_eq!(terminal_notify_line(&json!({"body":"Detail"})), "Detail");
    assert_eq!(terminal_notify_line(&Value::Null), "");
}

#[test]
fn osc9_support_detection_and_clipping() {
    use super::notifier::{NOTIFY_OSC_MAX, present_terminal_notify, terminal_supports_osc9};
    let env = HashMap::from([("TERM".to_string(), "dumb".to_string())]);
    assert!(!terminal_supports_osc9(&env));
    assert!(terminal_supports_osc9(&HashMap::from([(
        "TERM_PROGRAM".into(),
        "iTerm.app".into()
    )])));
    assert!(terminal_supports_osc9(&HashMap::from([(
        "TERM".into(),
        "xterm-256color".into()
    )])));
    assert!(!terminal_supports_osc9(&HashMap::new()));

    let mut out = Vec::new();
    present_terminal_notify(&mut out, &json!({"body":"Ready"}), &env);
    assert_eq!(out, b"\x07");

    let env = HashMap::from([("TERM_PROGRAM".into(), "iTerm.app".into())]);
    let mut out = Vec::new();
    present_terminal_notify(
        &mut out,
        &json!({"title":"Ready","body": format!("{}\x07\x1b[31mc", "x".repeat(250))}),
        &env,
    );
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with("\x07\x1b]9;"));
    assert!(text.ends_with("\x07"));
    let payload = text
        .trim_start_matches("\x07\x1b]9;")
        .trim_end_matches('\x07');
    assert_eq!(payload.chars().count(), NOTIFY_OSC_MAX);
    assert!(!payload.contains('\x07'));
}

/// A tiny fake v3 service: the PTY dashboard needs health, hello, a snapshot
/// and the session exchange; it never needs a real task store.
fn fake_service() -> (u16, std::sync::mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop, recv) = std::sync::mpsc::channel::<()>();
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let snapshot = json!({
            "protocol": "3.0.0",
            "seq": 120,
            "snapshot": {
                "v": 1, "seq": 120, "at": 1_800_000_000, "budget": null,
                "mode": {"mode":"normal","previous":null,"strategy":"default","at":1_799_992_800},
                "tasks": [], "counts": {}, "attention": [], "activity": [], "service": {}
            }
        })
        .to_string();
        let hello = json!({
            "protocol":"3.0.0", "pacer":"test", "ops":["snapshot.get","client.register","update.check"], "events":["notify"]
        })
        .to_string();
        while recv.try_recv().is_err() {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_millis(500)))
                        .unwrap();
                    let mut request = [0u8; 4096];
                    let _ = stream.read(&mut request);
                    let line = String::from_utf8_lossy(&request)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let (status, body) = if line.contains("/health") {
                        (200, r#"{"ok":true}"#.to_string())
                    } else if line.contains("/v3/snapshot") {
                        (200, snapshot.clone())
                    } else if line.contains("/v3/hello") {
                        (200, hello.clone())
                    } else {
                        (200, r#"{"result":{"client_id":"client-test"}}"#.to_string())
                    };
                    let extra = if line.contains("/health") {
                        "x-pacer: 1\r\n"
                    } else {
                        ""
                    };
                    let response = format!(
                        "HTTP/1.1 {status} OK\r\n{extra}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    (port, stop)
}

#[test]
#[ignore = "exercises a real script(1) PTY; run manually with --ignored (see .work/reviews/b11-2-ct11.md)"]
fn pty_q_exits_zero_and_wraps_the_alternate_screen() {
    if std::env::var_os("SKIP_PACER_PTY_TESTS").is_some() {
        return;
    }
    use std::process::{Command, Stdio};
    let (port, stop) = fake_service();
    let dir = std::env::temp_dir().join(format!("pacer-dashboard-pty-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let pacer_home = dir.join(".pacer");
    let _ = std::fs::create_dir_all(&pacer_home);
    // A token makes `Client::connect` choose HTTP so the fake service is used.
    std::fs::write(pacer_home.join("token"), "test-token\n").unwrap();
    let exe = std::env::var("PACER_TEST_BIN").unwrap_or_else(|_| {
        let current = std::env::current_exe().unwrap();
        current
            .parent()
            .and_then(|deps| deps.parent())
            .map(|debug| debug.join("pacer").to_string_lossy().into_owned())
            .unwrap_or_else(|| "pacer".to_string())
    });
    if !std::path::Path::new(&exe).is_file() {
        eprintln!("skipping PTY test: no pacer binary at {exe}");
        return;
    }
    let mut command = Command::new("script");
    if cfg!(target_os = "macos") {
        command.args(["-q", "/dev/null", exe.as_str(), "dashboard"]);
    } else {
        // Linux script needs -c; pass argv through a quoted command string.
        command.args(["-qec", &format!("{exe} dashboard"), "/dev/null"]);
    }
    // Never inherit the executor session's role/grants into the fake service.
    for name in [
        "PACER_ROLE",
        "PACER_TASK_ID",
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
    let child = command
        .env("HOME", &dir)
        .env("PACER_HOME", dir.join(".pacer"))
        .env("PACER_PORT", port.to_string())
        .env("PACER_CORE_ARGV", r#"["/nonexistent/pacer-core"]"#)
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("TZ", "Asia/Ho_Chi_Minh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = child;
    // Let the dashboard enter raw mode before sending the quit key.
    thread::sleep(Duration::from_millis(300));
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"q").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    stop.send(()).ok();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr={:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(ENTER_SCREEN),
        "missing alternate screen enter"
    );
    assert!(
        text.contains(LEAVE_SCREEN),
        "missing alternate screen leave"
    );
}
