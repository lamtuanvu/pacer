//! Integration tests for the native admin-surface commands (B10-4 slice):
//! `setup`, `install`, `uninstall`, `integrations`, `account`, `runner`,
//! `service`, `update`, `open`, `orca`, `bench`, `plugin` plus the desktop
//! `--pacer-*` flags.
//!
//! These run the native `pacer` binary against a temporary `PACER_HOME` and a
//! fake `launchctl`/`systemctl` on `PATH`. Machine bodies (requested from the
//! core) are not exercised here; the case covers argument parsing, refusals and
//! local exits that the native binary performs without a service.

#![allow(clippy::unwrap_used)]
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn pacer() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pacer"));
    c.env_remove("PACER_BIN")
        .env_remove("PACER_CORE_ARGV")
        .env_remove("PACER_ROLE");
    c
}

/// A temporary HOME with an empty PACER_HOME skeleton (no token), and fake
/// `launchctl` / `systemctl` binaries on PATH so service-touching commands have
/// something deterministic to run.
struct Harness {
    dir: tempfile::TempDir,
    bin: std::path::PathBuf,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        // launchctl that just echoes its arguments and exits 0.
        write_sh(&bin.join("launchctl"), "#!/bin/sh\nexit 0");
        // systemctl that echoes its arguments and exits 0.
        write_sh(&bin.join("systemctl"), "#!/bin/sh\nexit 0");
        Harness { dir, bin }
    }

    fn home(&self) -> std::path::PathBuf {
        self.dir.path().join("pacer-home")
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = pacer();
        c.env("HOME", self.dir.path())
            .env("PACER_HOME", self.home())
            .env("PACER_CORE_ARGV", r#"["/nonexistent/pacer-core"]"#)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        c.args(args);
        c
    }
}

fn write_sh(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn setup_unknown_planner_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["setup", "bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.starts_with("usage: pacer setup"), "stderr was: {err}");
}

#[test]
fn init_unknown_planner_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["init", "--planner", "nope"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(
        err.starts_with("unknown planner; choose claude-code, codex, cursor, opencode"),
        "stderr was: {err}"
    );
}

#[test]
fn install_unknown_planner_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["install", "nope"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(
        err.starts_with("pacer: unknown planner nope"),
        "stderr was: {err}"
    );
}

#[test]
fn install_both_mcp_flags_is_usage_error() {
    let h = Harness::new();
    let o = h
        .cmd(&["install", "claude-code", "--mcp", "--no-mcp"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.starts_with("usage: pacer install"), "stderr was: {err}");
}

#[test]
fn integrations_unknown_subcommand_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["integrations", "bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(
        err.starts_with("usage: pacer integrations"),
        "stderr was: {err}"
    );
}

#[test]
fn orca_unknown_subcommand_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["orca", "bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.starts_with("usage: pacer orca"), "stderr was: {err}");
}

#[test]
fn bench_unknown_flag_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["bench", "--bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(
        err.starts_with("pacer: unknown flag: --bogus"),
        "stderr was: {err}"
    );
}

#[test]
fn desktop_flags_reject_arguments() {
    let h = Harness::new();
    let o = h.cmd(&["--pacer-identity", "x"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8(o.stderr)
            .unwrap()
            .starts_with("usage: pacer --pacer-identity")
    );

    let o = h
        .cmd(&["--pacer-native-transport-test", "x"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(o.stderr).unwrap(),
        "Native transport smoke accepts no arguments\n"
    );
}

#[test]
fn executor_refuses_setup() {
    let h = Harness::new();
    let o = h
        .cmd(&["setup"])
        .env("PACER_ROLE", "executor")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8(o.stderr)
            .unwrap()
            .starts_with("pacer: PACER_ROLE=executor")
    );
}

#[test]
fn service_unknown_verb_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["service", "bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8(o.stderr)
            .unwrap()
            .starts_with("pacer: unknown service verb: bogus")
    );
}

#[test]
fn update_unknown_option_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["update", "--bogus"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8(o.stderr)
            .unwrap()
            .starts_with("unknown option --bogus")
    );
}

#[test]
fn plugin_without_arguments_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["plugin"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8(o.stderr)
            .unwrap()
            .starts_with("usage: pacer plugin")
    );
}

#[test]
fn uninstall_unknown_planner_is_usage_error() {
    let h = Harness::new();
    let o = h.cmd(&["uninstall", "nope"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(
        err.starts_with("pacer: unknown planner nope"),
        "stderr was: {err}"
    );
}
