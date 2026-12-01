#![allow(clippy::unwrap_used)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};
fn pacer() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pacer"));
    c.env_remove("PACER_BIN").env_remove("PACER_CORE_ARGV");
    c
}

#[test]
fn run_no_args() {
    let o = pacer().args(["_run"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("usage: pacer _run"));
}

#[test]
fn session_no_args() {
    let o = pacer().args(["_session"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("usage: pacer _session <run-dir>"));
}

#[test]
fn task_history_extra_arg() {
    let o = pacer().args(["_task-history", "x"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("usage: pacer _task-history"));
}

#[test]
fn task_history_pipe() {
    use std::io::Write;
    let mut child = pacer()
        .env("PACER_HISTORY_PARENT_PIPE", "1")
        .args(["_task-history"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // close stdin immediately
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn activity_no_lock() {
    let o = pacer().args(["_activity"]).output().unwrap();
    assert!(o.status.code() == Some(0) || o.status.code() == Some(1));
}