#![allow(clippy::unwrap_used)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

fn pacer() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pacer"));
    c.env_remove("PACER_BIN").env_remove("PACER_CORE_ARGV");
    c
}

fn fake_core() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("core.sh");
    fs::write(
        &fake,
        "#!/bin/sh\nprintf '%s|' \"$@\"; printf 'BIN=%s' \"$PACER_BIN\"\nexit 7\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    (dir, fake)
}

fn with_fake_core(fake: &std::path::Path) -> Command {
    let mut c = pacer();
    c.env(
        "PACER_CORE_ARGV",
        serde_json::to_string(&[fake.to_str().unwrap(), "prefix"]).unwrap(),
    );
    c
}

fn expected_bin() -> String {
    fs::canonicalize(env!("CARGO_BIN_EXE_pacer"))
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn plugin_run_forwards_id_and_sets_pacer_bin() {
    let (_dir, fake) = fake_core();
    let o = with_fake_core(&fake)
        .args(["plugin", "run", "pacer-notify"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(7));
    assert_eq!(
        String::from_utf8(o.stdout).unwrap(),
        format!("prefix|plugin|run|pacer-notify|BIN={}", expected_bin())
    );
}

#[test]
fn plugin_run_without_id_is_usage() {
    let (_dir, fake) = fake_core();
    let o = with_fake_core(&fake)
        .args(["plugin", "run"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(o.stderr).unwrap(),
        "usage: pacer plugin run <id>\n"
    );
    assert_eq!(o.stdout, b"");
}

#[test]
fn plugin_run_with_extra_args_is_usage() {
    let (_dir, fake) = fake_core();
    let o = with_fake_core(&fake)
        .args(["plugin", "run", "a", "b"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(o.stderr).unwrap(),
        "usage: pacer plugin run <id>\n"
    );
    assert_eq!(o.stdout, b"");
}

#[test]
fn plugin_list_is_not_intercepted() {
    let (_dir, fake) = fake_core();
    let o = with_fake_core(&fake)
        .args(["plugin", "list"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(7));
    assert_eq!(
        String::from_utf8(o.stdout).unwrap(),
        format!("prefix|plugin|list|BIN={}", expected_bin())
    );
}
