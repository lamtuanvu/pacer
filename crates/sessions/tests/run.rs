#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_sessions::{
    env::native_terminal_env,
    reports::{
        ReportError, ReportSource, clean_summary, read_report, write_report, write_report_at,
    },
    run::{read_run, wrapper_alive},
    secrets::session_secrets,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, FileTimes},
    process::{Child, Command, Stdio},
    time::{Duration, UNIX_EPOCH},
};

struct KillOnDrop(Option<Child>);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn read_run_matches_typescript_run_parity_goldens() {
    let rows: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/sessions/run-parity.json"
    ))
    .unwrap();
    let own_pid = std::process::id() as i64;
    for row in rows.as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let use_own_pid = row["useOwnPid"].as_bool() == Some(true);
        if use_own_pid {
            fs::write(dir.path().join("pid"), own_pid.to_string()).unwrap();
        }
        for (name, content) in row["files"].as_object().unwrap() {
            fs::write(dir.path().join(name), content.as_str().unwrap()).unwrap();
        }
        for (name, secs) in row["mtimes"].as_object().unwrap() {
            let when = UNIX_EPOCH + Duration::from_secs_f64(secs.as_f64().unwrap());
            let file = fs::OpenOptions::new()
                .write(true)
                .open(dir.path().join(name))
                .unwrap();
            file.set_times(FileTimes::new().set_modified(when)).unwrap();
        }
        let state = read_run(dir.path());
        if use_own_pid {
            assert_eq!(state.pid, Some(own_pid));
            assert!(!state.alive);
        }
        let mut actual = serde_json::to_value(&state).unwrap();
        if use_own_pid && actual["pid"].as_i64() == Some(own_pid) {
            actual["pid"] = json!("$OWN_PID");
        }
        assert_eq!(actual, row["state"], "scenario: {}", row["name"]);
    }
}

#[test]
fn wrapper_alive_checks_pid_validity_and_command_line() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!wrapper_alive(0, dir.path()));
    assert!(!wrapper_alive(-1, dir.path()));
    assert!(!wrapper_alive(99_999_999, dir.path()));
    assert!(!wrapper_alive(std::process::id() as i64, dir.path()));

    let script = dir.path().join("run.sh");
    fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let child = Command::new("/bin/sh")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id() as i64;
    let mut guard = KillOnDrop(Some(child));

    fs::write(dir.path().join("pid"), pid.to_string()).unwrap();
    assert!(wrapper_alive(pid, dir.path()));
    assert!(read_run(dir.path()).alive);

    fs::write(dir.path().join("exit"), "0").unwrap();
    let exited = read_run(dir.path());
    assert!(!exited.alive);
    assert_eq!(exited.exit, Some(0));

    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    fs::remove_file(dir.path().join("exit")).unwrap();
    assert!(!wrapper_alive(pid, dir.path()));
    assert!(!read_run(dir.path()).alive);
}

#[test]
fn session_secrets_reads_env_and_key_files() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("secrets")).unwrap();
    fs::write(
        home.path().join("secrets/openai.key"),
        "sk-file-secret-value\n",
    )
    .unwrap();
    fs::write(home.path().join("secrets/ignore.txt"), "not-a-key-file").unwrap();

    let env = BTreeMap::from([
        (
            "PACER_KEY_ANTHROPIC".to_string(),
            "ant-env-secret".to_string(),
        ),
        ("OTHER_VAR".to_string(), "not-a-pacer-key".to_string()),
    ]);
    let mut secrets = session_secrets(&env, home.path());
    secrets.sort();
    assert_eq!(secrets, vec!["ant-env-secret", "sk-file-secret-value\n"]);
}

#[test]
fn native_terminal_env_sets_truecolor_and_respects_keep_list() {
    let base = BTreeMap::from([
        ("NO_COLOR".to_string(), "1".to_string()),
        ("FORCE_COLOR".to_string(), "0".to_string()),
        ("TERM".to_string(), "dumb".to_string()),
        ("KEEP".to_string(), "yes".to_string()),
    ]);
    assert_eq!(
        native_terminal_env(&base, &[]),
        BTreeMap::from([
            ("COLORTERM".to_string(), "truecolor".to_string()),
            ("KEEP".to_string(), "yes".to_string()),
            ("TERM".to_string(), "xterm-256color".to_string()),
        ])
    );
    let keep = vec!["NO_COLOR".to_string()];
    assert_eq!(
        native_terminal_env(&base, &keep),
        BTreeMap::from([
            ("COLORTERM".to_string(), "truecolor".to_string()),
            ("KEEP".to_string(), "yes".to_string()),
            ("NO_COLOR".to_string(), "1".to_string()),
            ("TERM".to_string(), "xterm-256color".to_string()),
        ])
    );
    assert_eq!(base.get("NO_COLOR").map(String::as_str), Some("1"));
}

#[test]
fn reports_clean_read_and_write_match_typescript() {
    assert_eq!(
        clean_summary("hello\x00\x07\x1b\x7f\u{0080}\u{009f}\n\tworld"),
        "hello\n\tworld"
    );

    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        write_report(dir.path(), "unknown", "ok", None),
        Err(ReportError::InvalidStatus)
    );
    assert_eq!(
        write_report(dir.path(), "done", "\x00\x07  ", None),
        Err(ReportError::InvalidSummary)
    );
    assert_eq!(
        write_report(dir.path(), "done", &"😀".repeat(8001), None),
        Err(ReportError::InvalidSummary)
    );

    write_report_at(dir.path(), "needs-input", "  Approve?\x07  ", None, 100.0).unwrap();
    assert_eq!(read_report(dir.path()).unwrap().status, "needs-input");
    assert_eq!(read_report(dir.path()).unwrap().summary, "Approve?");

    write_report_at(
        dir.path(),
        "done",
        "Finished",
        Some(ReportSource::Agent),
        200.0,
    )
    .unwrap();
    let done = read_report(dir.path()).unwrap();
    assert_eq!(done.status, "done");
    assert_eq!(done.source.as_deref(), Some("agent"));
    assert_eq!(serde_json::to_value(&done).unwrap()["at"], json!(200));

    // Terminal report.json sticks in non-conversation mode.
    write_report_at(
        dir.path(),
        "failed",
        "Late failure",
        Some(ReportSource::User),
        300.0,
    )
    .unwrap();
    assert_eq!(read_report(dir.path()).unwrap().status, "done");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["report.json", "session-status.json"] {
            assert_eq!(
                fs::metadata(dir.path().join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    // Conversation mode reads session-status.json only and allows post-done updates.
    let conv = tempfile::tempdir().unwrap();
    fs::write(
        conv.path().join("interactive.json"),
        r#"{"interactionMode":"conversation"}"#,
    )
    .unwrap();
    write_report_at(conv.path(), "done", "First turn", None, 10.0).unwrap();
    assert!(!conv.path().join("report.json").exists());
    assert_eq!(read_report(conv.path()).unwrap().summary, "First turn");
    write_report_at(conv.path(), "running", "Next turn", None, 20.0).unwrap();
    assert_eq!(read_report(conv.path()).unwrap().status, "running");
}
