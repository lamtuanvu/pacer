//! Attach / takeover replay golden (`B10-5`). Replays the recording fixture
//! against the native `attach` binary and byte-verifies the transcript against
//! the TypeScript-recorded output in `attach-replay.json`.
//!
//! The fixture lives at `test/fixtures/session/attach-replay/`; the recorder
//! seeds it into a copied `basic` home, the case runs `attach <id> --replay
//! --read-only`, and the recorded stdout is compared here against the native
//! binary. `seedFiles` values are written verbatim (the recording is
//! byte-preserving: every encoded byte is < 128), and `service: "none"`
//! forces the local (`inprocess`) client so the case never touches a real
//! service. Offline replay neither needs nor creates a PTY, so no TTY is
//! required to run this test.

#![allow(clippy::unwrap_used)]

use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::Command;

const HOMES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../cli/tests/golden/homes");
const GOLDEN: &str = include_str!("../../cli/tests/golden/cli/attach-replay.json");

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn attach_replay_matches_type_script() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(golden["schema"], 1);
    let cases = golden["cases"].as_array().expect("no attach cases");
    assert_eq!(cases.len(), 1, "expected exactly one attach-replay case");

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("pacer-home");
    let user = temp.path().join("user");

    let case = &cases[0];
    let name = case["name"].as_str().unwrap();
    assert_eq!(name, "attach-replay");
    let home_name = case["home"].as_str().unwrap();
    copy_tree(&Path::new(HOMES).join(home_name), &home);
    std::fs::create_dir_all(&user).unwrap();

    if let Some(seed) = case["seedFiles"].as_object() {
        for (rel, content) in seed {
            let text = content.as_str().unwrap();
            let target = home.join(rel);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, text.as_bytes()).unwrap();
        }
    }

    let argv: Vec<String> = case["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    let expect_code = case["expect"]["code"].as_i64().unwrap() as i32;
    let expect_stdout = case["expect"]["stdout"].as_str().unwrap();
    let expect_stderr = case["expect"]["stderr"].as_str().unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_pacer"));
    for name in [
        "NO_COLOR",
        "PACER_API",
        "PACER_PORT",
        "PACER_ROLE",
        "PACER_TASK_ID",
        "PACER_ENFORCEMENT_TOKEN",
        "CLAUDECODE",
        "CODEX_THREAD_ID",
    ] {
        command.env_remove(name);
    }
    let env_extra: HashMap<String, String> = case
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    for (k, v) in env_extra {
        command.env(k, v);
    }
    command
        .env("HOME", &user)
        .env("PACER_HOME", &home)
        .env("TZ", "Asia/Ho_Chi_Minh")
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_CORE_ARGV", r#"["/nonexistent/pacer-core"]"#)
        .env("PACER_API", "inprocess")
        .args(&argv)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(case["stdin"].as_str().unwrap_or("").as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();

    let code = output.status.code().unwrap_or(1);
    let out = String::from_utf8_lossy(&output.stdout).into_owned();
    let err = String::from_utf8_lossy(&output.stderr).into_owned();

    assert_eq!(code, expect_code, "attach-replay exit code; stdout={out:?}; stderr={err:?}");
    assert_eq!(out, expect_stdout, "attach-replay stdout");
    assert_eq!(err, expect_stderr, "attach-replay stderr");
}