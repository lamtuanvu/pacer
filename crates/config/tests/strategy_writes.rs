#![allow(clippy::unwrap_used)]

use pacer_config::strategy_write::{SaveOptions, remove_strategy, save_strategy, use_strategy};
use pacer_config::{notifications, write};
use serde_json::Value;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/strategy-read/named.json"
    ))
    .unwrap();
    for (relative, content) in fixture["files"].as_object().unwrap() {
        let path = dir.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = content
            .as_str()
            .unwrap()
            .replace("providers:", "accounts:")
            .replace("claude-code: {}", "claude-code: {kind: claude}")
            .replace("codex: {}", "codex: {kind: codex}");
        fs::write(path, text).unwrap();
    }
    fs::write(dir.path().join("active"), "work\n").unwrap();
    dir
}

#[test]
fn activation_preserves_strategy_bytes_and_switches_back() {
    let dir = home();
    let named = dir.path().join("strategies/work.yaml");
    let before = fs::read(&named).unwrap();
    assert_eq!(
        use_strategy(dir.path(), "work").unwrap()["path"],
        named.to_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("active")).unwrap(),
        "work\n"
    );
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(dir.path().join("active"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(fs::read(&named).unwrap(), before);
    assert_eq!(
        use_strategy(dir.path(), "default").unwrap()["name"],
        "default"
    );
    assert!(!dir.path().join("active").exists());
    assert_eq!(fs::read(&named).unwrap(), before);
}

#[test]
fn failed_activation_and_protected_removal_leave_files_alone() {
    let dir = home();
    let active = fs::read(dir.path().join("active")).unwrap();
    assert_eq!(
        use_strategy(dir.path(), "missing").unwrap_err().to_string(),
        "unknown strategy \"missing\""
    );
    assert!(use_strategy(dir.path(), "broken").is_err());
    assert_eq!(
        remove_strategy(dir.path(), "default")
            .unwrap_err()
            .to_string(),
        "invalid strategy name \"default\"; default is protected"
    );
    assert_eq!(
        remove_strategy(dir.path(), "work").unwrap_err().to_string(),
        "cannot delete the active strategy"
    );
    assert_eq!(fs::read(dir.path().join("active")).unwrap(), active);
    assert!(dir.path().join("strategies/work.yaml").exists());
}

#[test]
fn removal_deletes_only_inactive_named_file() {
    let dir = home();
    use_strategy(dir.path(), "default").unwrap();
    assert_eq!(
        remove_strategy(dir.path(), "work").unwrap(),
        serde_json::json!({"name":"work","deleted":true})
    );
    assert!(!dir.path().join("strategies/work.yaml").exists());
    assert!(dir.path().join("strategy.yaml").exists());
    assert_eq!(
        remove_strategy(dir.path(), "work").unwrap_err().to_string(),
        "unknown strategy \"work\""
    );
}

#[cfg(unix)]
#[test]
fn activation_modes_under_both_umasks() {
    let executable = std::env::current_exe().unwrap();
    for mask in ["022", "077"] {
        let output = std::process::Command::new("sh")
            .args(["-c", "umask \"$1\"; shift; exec \"$@\"", "sh", mask])
            .arg(&executable)
            .args([
                "--exact",
                "activation_modes_under_umask_child",
                "--nocapture",
            ])
            .env("PACER_STRATEGY_UMASK_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "mask {mask}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "mask {mask}: child test did not run"
        );
    }
}

#[cfg(unix)]
#[test]
fn activation_modes_under_umask_child() {
    if std::env::var_os("PACER_STRATEGY_UMASK_CHILD").is_none() {
        return;
    }
    let dir = home();
    let active = dir.path().join("active");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&active, fs::Permissions::from_mode(0o644)).unwrap();
    use_strategy(dir.path(), "work").unwrap();
    assert_eq!(
        fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(active).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let settings = dir.path().join("settings.json");
    fs::write(&settings, "{}").unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o644)).unwrap();
    notifications::set_level(dir.path(), "all").unwrap();
    assert_eq!(
        fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let strategies = dir.path().join("strategies");
    fs::set_permissions(&strategies, fs::Permissions::from_mode(0o755)).unwrap();
    save_strategy(
        dir.path(),
        "review",
        &serde_json::json!({"from":"default","description":""}),
        "approved",
        SaveOptions {
            who: "agent",
            now_iso: "2026-11-01T00:00:00.000Z",
            overwrite: false,
            active_ok: false,
        },
    )
    .unwrap();
    assert_eq!(
        fs::metadata(&strategies).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let review = strategies.join("review.yaml");
    assert_eq!(
        fs::metadata(review).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let default = dir.path().join("strategy.yaml");
    fs::set_permissions(&default, fs::Permissions::from_mode(0o644)).unwrap();
    write::atomic_strategy_write(&default, "private\n").unwrap();
    assert_eq!(
        fs::metadata(default).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn deeply_nested_notifications_preserve_existing_data_and_surrogates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let nested = format!("{}1e400{}", "[".repeat(140), "]".repeat(140));
    let original = format!("{{\"other\":42,\"nested\":{nested}}}");
    std::fs::write(&path, original).unwrap();
    notifications::set_level(dir.path(), "all").unwrap();
    let result = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        result,
        format!(
            "{{\"other\":42,\"nested\":{}null{},\"notifications\":\"all\"}}",
            "[".repeat(140),
            "]".repeat(140)
        )
    );
    let unsupported = format!("{{\"nested\":{nested},\"surrogate\":\"\\uD800\"}}");
    std::fs::write(&path, &unsupported).unwrap();
    notifications::set_level(dir.path(), "all").unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\\ud800"));
    assert!(saved.contains("\"notifications\":\"all\""));
    let near_limit = format!("{{\"nested\":{}0{}}}", "[".repeat(500), "]".repeat(500));
    std::fs::write(&path, &near_limit).unwrap();
    notifications::set_level(dir.path(), "all").unwrap();
    let too_deep = format!("{{\"nested\":{}0{}}}", "[".repeat(513), "]".repeat(513));
    std::fs::write(&path, &too_deep).unwrap();
    notifications::set_level(dir.path(), "all").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!(
            "{{\"nested\":{}0{},\"notifications\":\"all\"}}",
            "[".repeat(513),
            "]".repeat(513)
        )
    );
}

/// N17: a symlinked `strategies` directory is refused, never followed, and its target keeps its
/// mode; the default strategy and `strategy use default` keep working.
#[cfg(unix)]
#[test]
fn a_symlinked_strategies_directory_is_refused_and_its_target_left_alone() {
    let dir = home();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("elsewhere");
    fs::rename(dir.path().join("strategies"), &target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join("strategies")).unwrap();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let refused = |error: String| {
        assert!(
            error.contains("strategies directory is a symbolic link"),
            "{error}"
        );
    };
    refused(
        pacer_config::strategy::load_strategy(dir.path())
            .unwrap_err()
            .to_string(),
    );
    refused(
        pacer_config::strategy::list_strategies(dir.path())
            .unwrap_err()
            .to_string(),
    );
    refused(
        write::atomic_strategy_write(&dir.path().join("strategies/work.yaml"), "x: 1\n")
            .unwrap_err()
            .to_string(),
    );
    let draft = serde_json::json!({"from": "default"});
    let options = SaveOptions {
        who: "test",
        now_iso: "2026-12-16T00:00:00.000Z",
        overwrite: false,
        active_ok: false,
    };
    refused(
        save_strategy(dir.path(), "fresh", &draft, "reason", options)
            .unwrap_err()
            .to_string(),
    );
    assert_eq!(mode(&target), 0o755);
    assert!(!target.join("fresh.yaml").exists());

    assert_eq!(
        use_strategy(dir.path(), "default").unwrap()["name"],
        "default"
    );
    assert!(!dir.path().join("active").exists());
}

/// N18: a bad `active` name (here one that fails the name rule) does not block
/// `strategy use default`, and the switch removes the `active` file.
#[test]
fn a_bad_active_name_does_not_block_using_default() {
    let dir = home();
    for bad in ["Bad Name!", "../escape", "missing"] {
        fs::write(dir.path().join("active"), format!("{bad}\n")).unwrap();
        let used = use_strategy(dir.path(), "default").unwrap();
        assert_eq!(used["name"], "default", "{bad}");
        assert!(!dir.path().join("active").exists(), "{bad}");
    }
}

/// N19: the TypeScript `checkName` (src/strategy/service.ts:13) appends "; default is
/// protected" to every invalid name on a write path, not only to `default`. Rust matches
/// that text; a read path (no `writable`) carries no suffix.
#[test]
fn invalid_write_names_carry_the_typescript_protected_suffix() {
    let dir = home();
    assert_eq!(
        remove_strategy(dir.path(), "Bad_Name")
            .unwrap_err()
            .to_string(),
        "invalid strategy name \"Bad_Name\"; default is protected"
    );
    assert_eq!(
        show_strategy_name_error(dir.path(), "Bad_Name"),
        "unknown strategy \"Bad_Name\""
    );
}

fn show_strategy_name_error(home: &std::path::Path, name: &str) -> String {
    pacer_config::strategy::show_strategy(home, name)
        .unwrap_err()
        .to_string()
}
