//! S2.1 acceptance at crate level: keys, launch env, render, state, redaction.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use pacer_endpoints::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use support::{ENDPOINTS, Fixture, KEY, mode};

fn leaked(fx: &Fixture, needle: &str, except: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    fx.all_files(fx.root())
        .into_iter()
        .filter(|p| !except.contains(p))
        .filter(|p| {
            std::fs::read(p)
                .map(|b| String::from_utf8_lossy(&b).contains(needle))
                .unwrap_or(false)
        })
        .collect()
}

/// 1: a file key renders a placeholder, mode 0600, and the key bytes are in one file only.
#[test]
fn a_file_key_launches_with_a_placeholder_and_the_key_stays_in_its_own_file() {
    let fx = Fixture::new();
    fx.security_stub();
    fx.write_strategy(ENDPOINTS);
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("ep", "file", KEY).unwrap();
    let launch = launch_env(&fx.ctx, &keys, Some("ep")).unwrap();
    let path = config_path(&fx.ctx);
    assert_eq!(launch.env["OPENCODE_CONFIG"], path.display().to_string());
    assert_eq!(launch.secret_names(), ["PACER_KEY_EP"]);
    assert_eq!(launch.secrets["PACER_KEY_EP"].expose(), KEY);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let ep = &config["provider"]["pacer-ep"];
    assert_eq!(ep["options"]["apiKey"], "{env:PACER_KEY_EP}");
    assert_eq!(ep["options"]["baseURL"], "https://example.test/v1");
    assert_eq!(ep["npm"], "@ai-sdk/openai-compatible");
    assert_eq!(ep["name"], "ep (pacer)");
    assert_eq!(ep["models"]["m1"]["name"], "Model One");
    assert_eq!(ep["models"]["m1"]["limit"]["context"], 1000);
    assert_eq!(ep["models"]["m1"]["tool_call"], true);
    assert_eq!(config["provider"]["pacer-kc"]["models"]["m2"]["name"], "m2");
    assert!(
        config["provider"]["pacer-open"]["options"]
            .get("apiKey")
            .is_none()
    );
    let key_file = keys.key_path("ep");
    assert_eq!(mode(&key_file), 0o600);
    assert_eq!(mode(key_file.parent().unwrap()), 0o700);
    assert_eq!(
        leaked(&fx, KEY, std::slice::from_ref(&key_file)),
        Vec::<std::path::PathBuf>::new()
    );
    // Debug output never shows the key.
    assert!(!format!("{launch:?}").contains(KEY));
    assert!(
        fx.argv_log().is_empty(),
        "a file key must not touch the Keychain"
    );
}

/// 2: a Keychain key goes through `security`, never argv, and exit 44 is absent.
#[test]
fn the_keychain_key_never_reaches_argv_and_a_missing_item_is_absent() {
    let fx = Fixture::new();
    fx.security_stub();
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(keys.read("kc", "keychain").unwrap(), None);
    assert!(!keys.has("kc", "keychain").unwrap());
    keys.delete("kc", "keychain").unwrap();
    keys.write("kc", "keychain", KEY).unwrap();
    assert!(keys.has("kc", "keychain").unwrap());
    assert_eq!(keys.read("kc", "keychain").unwrap().unwrap().expose(), KEY);
    keys.delete("kc", "keychain").unwrap();
    assert!(!keys.has("kc", "keychain").unwrap());
    let argv = fx.argv_log();
    assert!(!argv.contains(KEY), "{argv}");
    assert!(!argv.contains(&hex::encode(KEY)), "{argv}");
    // Only the calls this feature makes, in order, all with the pacer service.
    let lines: Vec<&str> = argv.lines().collect();
    assert_eq!(
        lines,
        [
            "find-generic-password -s pacer -a endpoint/kc -w",
            "find-generic-password -s pacer -a endpoint/kc",
            "delete-generic-password -s pacer -a endpoint/kc",
            "-i",
            "find-generic-password -s pacer -a endpoint/kc -w",
            "find-generic-password -s pacer -a endpoint/kc",
            "find-generic-password -s pacer -a endpoint/kc -w",
            "delete-generic-password -s pacer -a endpoint/kc",
            "find-generic-password -s pacer -a endpoint/kc",
        ]
    );
    // The value travelled on stdin, as hex.
    assert!(fx.stdin_log().contains(&hex::encode(KEY)));
}

#[test]
fn an_interactive_write_that_failed_silently_is_an_error_not_a_success() {
    let fx = Fixture::new();
    fx.security_stub();
    std::fs::write(fx.root().join("fail-add"), "").unwrap();
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(
        keys.write("kc", "keychain", KEY),
        Err(EndpointError::Keychain)
    );
}

#[test]
fn without_a_security_tool_on_path_the_store_is_unavailable_not_the_real_keychain() {
    let mut fx = Fixture::new();
    fx.ctx
        .env
        .insert("PATH".into(), fx.root().join("empty").display().to_string());
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(
        keys.has("kc", "keychain"),
        Err(EndpointError::KeychainUnavailable)
    );
    fx.ctx.env.remove("PATH");
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(
        keys.write("kc", "keychain", KEY),
        Err(EndpointError::KeychainUnavailable)
    );
}

#[test]
fn the_memory_keychain_stands_in_for_the_trait() {
    let fx = Fixture::new();
    let fake = Arc::new(MemoryKeychain::default());
    let keys = KeyStore::with_keychain(&fx.ctx, fake.clone());
    keys.write("kc", "keychain", KEY).unwrap();
    assert_eq!(keys.read("kc", "keychain").unwrap().unwrap().expose(), KEY);
    fake.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let error = keys.read("kc", "keychain").unwrap_err();
    assert!(!error.to_string().contains(KEY));
}

/// 3: concurrent renders never tear and the newest strategy wins.
#[test]
fn concurrent_renders_are_never_torn_and_the_last_write_wins() {
    let fx = Fixture::new();
    fx.write_strategy(ENDPOINTS);
    sync_config(&fx.ctx).unwrap();
    let path = config_path(&fx.ctx);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let (path, stop) = (path.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut torn = 0;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok(bytes) = std::fs::read(&path)
                    && serde_json::from_slice::<serde_json::Value>(&bytes).is_err()
                {
                    torn += 1;
                }
            }
            torn
        })
    };
    let writers: Vec<_> = (0..6)
        .map(|_| {
            let ctx = fx.ctx.clone();
            std::thread::spawn(move || {
                for _ in 0..15 {
                    sync_config(&ctx).unwrap();
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    // The newest strategy, written last, is what the file shows.
    fx.write_strategy("");
    sync_config(&fx.ctx).unwrap();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(reader.join().unwrap(), 0, "a reader saw a torn file");
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(config["provider"], serde_json::json!({}));
    assert_eq!(mode(&path), 0o600);
    let stray: Vec<_> = fx
        .all_files(&fx.ctx.pacer_home.join("opencode"))
        .into_iter()
        .filter(|p| p != &path)
        .collect();
    assert!(stray.is_empty(), "{stray:?}");
}

/// 5: a key file with a wider mode is refused and the message names the fix.
#[test]
fn a_key_file_wider_than_0600_is_refused_with_the_fix() {
    let fx = Fixture::new();
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("ep", "file", KEY).unwrap();
    let path = keys.key_path("ep");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = keys.read("ep", "file").unwrap_err();
    let text = error.to_string();
    assert!(
        matches!(error, EndpointError::KeyFileMode { mode: 0o644, .. }),
        "{text}"
    );
    assert!(text.contains("chmod 600"), "{text}");
    assert!(text.contains(&path.display().to_string()), "{text}");
    assert!(!text.contains(KEY));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(keys.read("ep", "file").is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(keys.read("ep", "file").unwrap().unwrap().expose(), KEY);
}

#[test]
fn a_linked_key_file_and_a_shared_secrets_directory_are_refused() {
    let fx = Fixture::new();
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("ep", "file", KEY).unwrap();
    let path = keys.key_path("ep");
    let other = fx.root().join("elsewhere.key");
    std::fs::write(&other, KEY).unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    assert!(matches!(
        keys.read("ep", "file"),
        Err(EndpointError::KeyFileKind { .. })
    ));
    std::fs::remove_file(&path).unwrap();
    std::fs::copy(&other, &path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let dir = path.parent().unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        keys.read("ep", "file"),
        Err(EndpointError::KeyDirMode { .. })
    ));
}

#[test]
fn key_sources_and_names_are_validated_and_env_and_none_behave() {
    let mut fx = Fixture::new();
    fx.ctx.env.insert("EP_KEY".into(), KEY.into());
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(keys.read("a", "env:EP_KEY").unwrap().unwrap().expose(), KEY);
    assert_eq!(keys.read("a", "env:MISSING").unwrap(), None);
    assert!(keys.has("a", "env:EP_KEY").unwrap());
    assert!(!keys.has("a", "env:MISSING").unwrap());
    assert!(keys.has("a", "none").unwrap());
    assert_eq!(keys.read("a", "none").unwrap(), None);
    assert_eq!(
        keys.write("a", "env:EP_KEY", KEY),
        Err(EndpointError::EnvKeyNotWritable)
    );
    assert_eq!(keys.write("a", "none", "").unwrap(), ());
    assert_eq!(keys.write("a", "file", ""), Err(EndpointError::EmptyKey));
    for bad in ["Up", "-x", "a b", "", "a/b", "../x"] {
        assert_eq!(
            keys.has(bad, "file"),
            Err(EndpointError::InvalidName),
            "{bad}"
        );
    }
    for bad in ["vault", "env:", "env:1X", "env:A-B", "keychain "] {
        assert_eq!(
            keys.has("a", bad),
            Err(EndpointError::InvalidSource),
            "{bad}"
        );
    }
    assert_eq!(key_env_name("my-ep-2"), "PACER_KEY_MY_EP_2");
}

#[test]
fn launching_fails_on_a_missing_key_and_has_no_secret_for_a_keyless_endpoint() {
    let fx = Fixture::new();
    fx.security_stub();
    fx.write_strategy(ENDPOINTS);
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(
        launch_env(&fx.ctx, &keys, Some("ep")).unwrap_err(),
        EndpointError::KeyMissing("ep".into())
    );
    let open = launch_env(&fx.ctx, &keys, Some("open")).unwrap();
    assert!(open.secrets.is_empty());
    assert!(launch_env(&fx.ctx, &keys, None).unwrap().secrets.is_empty());
    assert_eq!(
        launch_env(&fx.ctx, &keys, Some("claude")).unwrap_err(),
        EndpointError::NoConnection("claude".into())
    );
    keys.write("kc", "keychain", KEY).unwrap();
    let kc = launch_env(&fx.ctx, &keys, Some("kc")).unwrap();
    assert_eq!(kc.secrets_for_frame()["PACER_KEY_KC"], KEY);
    // The plain env holds only the config path; the key is on the secrets map alone.
    assert_eq!(kc.env.keys().collect::<Vec<_>>(), ["OPENCODE_CONFIG"]);
    assert!(!kc.env.values().any(|v| v.contains(KEY)));
    assert!(!fx.argv_log().contains(KEY));
}

#[test]
fn a_strategy_that_is_missing_cannot_render_and_the_error_has_no_path() {
    let fx = Fixture::new();
    let error = sync_config(&fx.ctx).unwrap_err();
    assert_eq!(error, EndpointError::Strategy);
    assert!(!config_path(&fx.ctx).exists());
}

#[test]
fn state_roundtrips_atomically_with_private_modes_and_rejects_a_bad_table() {
    let fx = Fixture::new();
    assert_eq!(
        read_endpoint_state(&fx.ctx, "ep").unwrap(),
        EndpointState::not_tested()
    );
    let ready = EndpointState {
        state: StateKind::Ready,
        detail: Some("ok".into()),
        checked_at: Some("2026-12-10T00:00:00Z".into()),
    };
    write_endpoint_state(&fx.ctx, "ep", &ready).unwrap();
    write_endpoint_state(&fx.ctx, "other", &EndpointState::not_tested()).unwrap();
    assert_eq!(read_endpoint_state(&fx.ctx, "ep").unwrap(), ready);
    let path = state_path(&fx.ctx);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert!(std::fs::read_to_string(&path).unwrap().ends_with("}\n"));
    reset_endpoint_state(&fx.ctx, "ep").unwrap();
    assert_eq!(
        read_endpoint_state(&fx.ctx, "ep").unwrap(),
        EndpointState::not_tested()
    );
    remove_endpoint_state(&fx.ctx, "ep").unwrap();
    remove_endpoint_state(&fx.ctx, "never").unwrap();
    std::fs::write(&path, r#"{"ep":{"state":"bogus"}}"#).unwrap();
    assert_eq!(
        read_endpoint_state(&fx.ctx, "ep"),
        Err(EndpointError::StateRead)
    );
    assert_eq!(
        write_endpoint_state(&fx.ctx, "ep", &ready),
        Err(EndpointError::StateRead)
    );
    assert_eq!(
        write_endpoint_state(&fx.ctx, "Bad Name", &ready),
        Err(EndpointError::InvalidName)
    );
    // Concurrent writers keep every entry.
    std::fs::remove_file(&path).unwrap();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let ctx = fx.ctx.clone();
            std::thread::spawn(move || {
                write_endpoint_state(&ctx, &format!("e{i}"), &EndpointState::not_tested()).unwrap()
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let table: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(table.as_object().unwrap().len(), 8);
}

#[test]
fn redaction_removes_keys_headers_and_assignments_and_picks_a_clean_first_line() {
    let secret = Secret::new(KEY);
    let text = format!("\u{1b}[0m\nrequest failed Authorization: Bearer {KEY}\nsecond line {KEY}");
    let line = redact_endpoint_error(&text, std::slice::from_ref(&secret));
    assert_eq!(line, "request failed Authorization: [redacted]");
    let full = redact_endpoint_message(&text, std::slice::from_ref(&secret));
    assert!(
        !full.contains(KEY) && full.contains("second line [redacted]"),
        "{full}"
    );
    assert_eq!(
        redact_endpoint_error("api_key=abc123 x", &[]),
        "api_key=[redacted] x"
    );
    assert_eq!(
        redact_endpoint_error("Bearer abc.def", &[]),
        "Bearer [redacted]"
    );
    assert_eq!(
        redact_endpoint_error("failed with sk-abcdef", &[]),
        "failed with [redacted]"
    );
    assert_eq!(redact_endpoint_error("   \n\n", &[]), "");
    // Clipped to 500 UTF-16 units without splitting a character.
    let clipped = redact_endpoint_error(&"é𝄞".repeat(400), &[]);
    assert!(clipped.encode_utf16().count() <= 500);
    // A multiline credential cannot leave a fragment behind.
    let multi = Secret::new("line-one\nline-two");
    assert_eq!(
        redact_endpoint_error("x line-one\nline-two y", &[multi]),
        "x [redacted] y"
    );
}

#[test]
fn configured_secrets_collect_readable_keys_and_the_service_token_only() {
    let mut fx = Fixture::new();
    fx.security_stub();
    fx.write_strategy(&format!("{ENDPOINTS}  envd:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://e.test/v1\n      key: env:EP_KEY\n      models: [{{id: m, context: 1, output: 1, tools: true}}]\n"));
    fx.ctx.env.insert("EP_KEY".into(), "from-env-key".into());
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("ep", "file", KEY).unwrap();
    // `kc` has no Keychain item: unreadable, skipped. A 0644 file is skipped too.
    std::fs::write(fx.ctx.pacer_home.join("token"), "svc-token\n").unwrap();
    let strategy = pacer_config::strategy::load_strategy(&fx.ctx.pacer_home).unwrap();
    let secrets = configured_secrets(&fx.ctx, &keys, &strategy["accounts"]);
    let values: Vec<&str> = secrets.iter().map(Secret::expose).collect();
    assert_eq!(values, [KEY, "from-env-key", "svc-token"]);
    assert!(!format!("{secrets:?}").contains(KEY));
}

#[test]
fn production_resolves_the_system_security_tool_and_ignores_path() {
    let fx = Fixture::new();
    fx.security_stub();
    let system = SecurityKeychain::system(&fx.ctx);
    assert_eq!(
        system.program(),
        Some(std::path::Path::new("/usr/bin/security"))
    );
    assert_eq!(SYSTEM_SECURITY, "/usr/bin/security");
    // Not run: only the resolved path is checked.
}

#[test]
fn a_test_context_never_resolves_security_in_a_system_directory() {
    let mut fx = Fixture::new();
    fx.ctx
        .env
        .insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    assert_eq!(SecurityKeychain::from_ctx(&fx.ctx).program(), None);
    let keys = KeyStore::from_ctx(&fx.ctx);
    assert_eq!(
        keys.has("kc", "keychain"),
        Err(EndpointError::KeychainUnavailable)
    );
}

#[test]
fn a_keychain_update_that_kept_the_old_value_is_an_error() {
    let fx = Fixture::new();
    fx.security_stub();
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("kc", "keychain", "first-key").unwrap();
    // The stub now ignores updates, as a failed `-U` would leave the old item.
    std::fs::write(fx.root().join("fail-add"), "").unwrap();
    assert_eq!(
        keys.write("kc", "keychain", "second-key"),
        Err(EndpointError::Keychain)
    );
    assert_eq!(
        keys.read("kc", "keychain").unwrap().unwrap().expose(),
        "first-key"
    );
}

#[test]
fn has_applies_the_same_file_checks_as_read() {
    let fx = Fixture::new();
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("ep", "file", KEY).unwrap();
    assert!(keys.has("ep", "file").unwrap());
    let path = keys.key_path("ep");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        keys.has("ep", "file"),
        Err(EndpointError::KeyFileMode { .. })
    ));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&path, "").unwrap();
    assert!(!keys.has("ep", "file").unwrap());
}

#[test]
fn a_key_file_over_64_kib_is_refused() {
    let fx = Fixture::new();
    let keys = KeyStore::from_ctx(&fx.ctx);
    keys.write("ep", "file", &"k".repeat(64 * 1024)).unwrap();
    assert!(keys.read("ep", "file").unwrap().is_some());
    keys.write("ep", "file", &"k".repeat(64 * 1024 + 1))
        .unwrap();
    assert!(matches!(
        keys.read("ep", "file"),
        Err(EndpointError::KeyFileTooLarge { .. })
    ));
}
