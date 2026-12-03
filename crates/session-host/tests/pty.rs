#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_session_host::pty;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    time::Duration,
};
use tempfile::tempdir;

#[test]
fn spawn_captures_output_defaults_term_and_reaps_child() {
    let dir = tempdir().unwrap();
    let mut env = BTreeMap::new();
    env.insert("PATH", "/bin:/usr/bin");
    env.insert("CUSTOM_KEY", "custom-value");
    let mut child = pty::spawn(
        &[
            "/bin/sh",
            "-c",
            "printf 'out:%s:%s:%s\\n' \"$TERM\" \"$CUSTOM_KEY\" \"$(pwd -P)\"",
        ],
        dir.path(),
        &env,
        80,
        24,
    )
    .unwrap();

    assert!(child.pid().is_some_and(|p| p > 0));
    let mut reader = child.try_clone_reader().unwrap();
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(status.exit_code(), 0);

    let text = String::from_utf8_lossy(&buf);
    let canonical = dir.path().canonicalize().unwrap();
    assert!(
        text.contains("out:xterm-256color:custom-value:"),
        "{text:?}"
    );
    assert!(
        text.contains(canonical.to_string_lossy().as_ref()),
        "{text:?}"
    );
}

#[test]
fn resize_and_writer_work_across_interactive_pty() {
    let dir = tempdir().unwrap();
    let env = BTreeMap::from([("PATH", "/bin:/usr/bin"), ("TERM", "xterm-256color")]);
    let mut child = pty::spawn(
        &[
            "/bin/sh",
            "-c",
            "stty -echo; read line; echo \"got:$line\"; stty size",
        ],
        dir.path(),
        &env,
        80,
        24,
    )
    .unwrap();

    assert_eq!(child.get_size().unwrap(), (80, 24));
    child.resize(100, 35).unwrap();
    assert_eq!(child.get_size().unwrap(), (100, 35));

    let mut reader = child.try_clone_reader().unwrap();
    let mut writer = child.take_writer().unwrap();
    writer.write_all(b"ping\n").unwrap();
    writer.flush().unwrap();

    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    drop(writer);
    let status = child.wait().unwrap();
    assert!(status.success());

    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("got:ping"), "{text:?}");
    assert!(text.contains("35 100"), "{text:?}");
}

#[test]
fn kill_terminates_long_running_child_without_hanging() {
    let dir = tempdir().unwrap();
    let env = BTreeMap::from([("PATH", "/bin:/usr/bin")]);
    let mut child = pty::spawn(&["/bin/sleep", "30"], dir.path(), &env, 80, 24).unwrap();
    let reader = child.try_clone_reader().unwrap();
    assert!(child.try_wait().unwrap().is_none());

    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    let handle = std::thread::spawn(move || {
        let mut r = reader;
        let mut sink = Vec::new();
        let _ = r.read_to_end(&mut sink);
    });
    std::thread::sleep(Duration::from_millis(20));
    handle.join().unwrap();
}

#[test]
fn rejects_empty_argv_and_missing_cwd() {
    let dir = tempdir().unwrap();
    let env = BTreeMap::<&str, &str>::new();
    assert!(pty::spawn::<&str, _, _, _>(&[], dir.path(), &env, 80, 24).is_err());
    assert!(pty::spawn(&["/bin/true"], &dir.path().join("missing"), &env, 80, 24).is_err());
}
