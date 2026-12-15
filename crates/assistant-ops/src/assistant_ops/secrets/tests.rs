#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
use std::{collections::HashMap, os::unix::fs::PermissionsExt};

fn ctx(dir: &std::path::Path, env: &[(&str, &str)]) -> Ctx {
    let mut vars: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    vars.entry("PATH".into())
        .or_insert_with(|| dir.join("bin").display().to_string());
    Ctx::with(dir.join("home"), dir.join("pacer"), vars, 1.0)
}

/// A `security` stub on the test's own PATH: it records its argv and prints a fake key. No real Keychain.
fn stub_security(dir: &std::path::Path, script: &str) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("security");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn strategy() -> Value {
    json!({"accounts": {
        "kc": {"kind": "endpoint", "connection": {"key": "keychain"}},
        "file-ep": {"kind": "endpoint", "connection": {"key": "file"}},
        "env-ep": {"kind": "endpoint", "connection": {"key": "env:EP_KEY"}},
        "none-ep": {"kind": "endpoint", "connection": {"key": "none"}},
        "Bad_Name": {"kind": "endpoint", "connection": {"key": "env:EP_KEY"}},
        "bad-source": {"kind": "endpoint", "connection": {"key": "env:1X"}},
        "claude": {"kind": "claude"}
    }})
}

#[tokio::test]
async fn keys_from_the_keychain_a_file_and_the_environment_and_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    stub_security(
        dir.path(),
        &format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nif [ \"$5\" = endpoint/kc ]; then echo kc-secret-value; exit 0; fi\nexit 44\n",
            log.display()
        ),
    );
    let ctx = ctx(dir.path(), &[("EP_KEY", "env-secret-value")]);
    std::fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
    std::fs::write(ctx.pacer_home.join("secrets/file-ep.key"), "file-secret\n").unwrap();
    std::fs::write(ctx.pacer_home.join("token"), "service-token\n").unwrap();
    let mut keys = configured_secrets(&ctx, &strategy()).await;
    keys.sort();
    assert_eq!(
        keys,
        [
            "env-secret-value",
            "file-secret",
            "file-secret\n",
            "kc-secret-value",
            "service-token"
        ]
    );
    // Only the one Keychain account was asked for, by the exact item pacer stores.
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "find-generic-password -s pacer -a endpoint/kc -w\n"
    );
}

#[tokio::test]
async fn a_missing_failing_or_absent_security_tool_skips_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    // No `security` on the caller's PATH at all.
    assert!(configured_secrets(&ctx, &strategy()).await.is_empty());
    stub_security(dir.path(), "#!/bin/sh\necho partial; exit 1\n");
    assert!(configured_secrets(&ctx, &strategy()).await.is_empty());
    stub_security(dir.path(), "#!/bin/sh\nexit 44\n");
    assert!(configured_secrets(&ctx, &strategy()).await.is_empty());
}

#[tokio::test]
async fn the_redactor_replaces_a_keychain_key_exactly() {
    let dir = tempfile::tempdir().unwrap();
    stub_security(dir.path(), "#!/bin/sh\necho 'plain words key'\n");
    let mut ctx = ctx(dir.path(), &[]);
    // A plain home keeps the expected text short; a temp home is covered in redact_tests.
    ctx.home = "/home/person".into();
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  kc: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:1/v1\", key: keychain, models: [{id: m1, context: 1000, output: 100, tools: true}]}}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n",
    )
    .unwrap();
    assert!(
        strategy::load(&ctx).is_ok(),
        "{:?}",
        strategy::load(&ctx).err()
    );
    let redactor = redactor_for(&ctx).await;
    let home = ctx.home.display().to_string();
    assert_eq!(
        redactor.text(&format!("use plain words key in {home}/x")),
        "use [redacted] in ~/x"
    );
}

#[tokio::test]
async fn a_key_file_with_a_trailing_newline_is_matched_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = ctx(dir.path(), &[]);
    ctx.home = "/home/person".into();
    std::fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
    std::fs::write(
        ctx.pacer_home.join("secrets/file-ep.key"),
        "zq-file-key-value \n",
    )
    .unwrap();
    let strategy =
        json!({"accounts": {"file-ep": {"kind": "endpoint", "connection": {"key": "file"}}}});
    let keys = configured_secrets(&ctx, &strategy).await;
    assert!(keys.contains(&"zq-file-key-value".to_owned()), "{keys:?}");
    let redactor = Redactor::new(keys, "/home/person".into());
    assert_eq!(
        redactor.text("use zq-file-key-value here"),
        "use [redacted] here"
    );
}

#[tokio::test]
async fn slow_keychain_reads_run_side_by_side() {
    let dir = tempfile::tempdir().unwrap();
    stub_security(dir.path(), "#!/bin/sh\nsleep 1\necho \"key-for-$5\"\n");
    let ctx = ctx(dir.path(), &[]);
    let accounts: serde_json::Map<String, Value> = (0..6)
        .map(|i| {
            (
                format!("kc{i}"),
                json!({"kind": "endpoint", "connection": {"key": "keychain"}}),
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let keys = configured_secrets(&ctx, &json!({"accounts": accounts})).await;
    assert_eq!(keys.len(), 6, "{keys:?}");
    assert_eq!(keys[0], "key-for-endpoint/kc0");
    // Six one-second reads one after another would take six seconds.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}
