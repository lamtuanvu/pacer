//! C4: the public S4 verbs, including the companion-core compatibility path.
#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::json;
use std::fs;

fn world(core: bool) -> Sandbox {
    let mut sb = Sandbox::new(if core {
        Opts::core_on()
    } else {
        Opts::core_off()
    });
    for tool in [
        "launchctl",
        "systemctl",
        "claude",
        "codex",
        "cursor-agent",
        "opencode",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb.stub_script("pacer", "#!/bin/sh\nexit 97\n");
    sb.set_env("PACER_BIN", sb.stubs_dir().join("pacer").to_str().unwrap());
    sb
}

#[test]
fn install_uninstall_preserve_user_config_and_owner_with_either_core_mode() {
    for core in [false, true] {
        let sb = world(core);
        let config = sb.home().join(".codex/AGENTS.md");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let original = "User instructions.\n";
        fs::write(&config, original).unwrap();
        let owner = json!({"schema":1,"owner":"cli","executable":config,"at":123});
        let owner_path = sb.pacer_home().join("owner.json");
        fs::write(&owner_path, owner.to_string()).unwrap();
        let install = sb.cli(&["install", "codex", "--no-mcp"]);
        assert_eq!(install.code, 0, "{core}: {install:?}");
        assert!(sb.home().join(".codex/skills/pacer/SKILL.md").exists());
        assert_ne!(fs::read_to_string(&config).unwrap(), original);
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(sb.pacer_home().join("install-manifest.json")).unwrap(),
        )
        .unwrap();
        let edited = manifest["planners"]["codex"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["path"] == config.to_str().unwrap())
            .unwrap();
        assert_eq!(edited["action"], "edited");
        let backup = edited["backup"].as_str().unwrap();
        assert_eq!(fs::read(backup).unwrap(), original.as_bytes());
        assert_eq!(fs::read_to_string(&owner_path).unwrap(), owner.to_string());
        let undo = sb.cli(&["uninstall", "codex"]);
        assert_eq!(undo.code, 0, "{core}: {undo:?}");
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
        assert!(!sb.home().join(".codex/skills/pacer/SKILL.md").exists());
        assert_eq!(fs::read_to_string(&owner_path).unwrap(), owner.to_string());
    }
}

#[test]
fn uninstall_all_only_removes_the_selected_home() {
    for core in [false, true] {
        let sb = world(core);
        let outside = sb.home().join("keep-me.txt");
        fs::write(&outside, "unrelated").unwrap();
        fs::write(sb.pacer_home().join("fixture.txt"), "remove").unwrap();
        let result = sb.cli(&["uninstall", "--all", "--yes"]);
        assert_eq!(result.code, 0, "{result:?}");
        assert!(!sb.pacer_home().exists());
        assert_eq!(fs::read_to_string(outside).unwrap(), "unrelated");
    }
}

#[test]
fn desktop_owner_defers_update_and_service_before_effects_in_both_modes() {
    for core in [false, true] {
        let mut sb = world(core);
        let app = sb.home().join("fixture.app");
        sb.set_env("PACER_APP_PATH", app.to_str().unwrap());
        sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", "dev.pacer.desktop.fixture");
        let owner = json!({"schema":1,"owner":"desktop","executable":app.join("Contents/Resources/pacer"),"at":123});
        let path = sb.pacer_home().join("owner.json");
        fs::write(&path, owner.to_string()).unwrap();
        for args in [&["update"][..], &["service", "install"][..]] {
            let result = sb.cli(args);
            assert_eq!(result.code, 2, "{result:?}");
            assert!(
                result.stderr.contains("managed by the pacer app"),
                "{result:?}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), owner.to_string());
        }
    }
}

#[test]
fn old_updater_can_refresh_integrations_as_json_in_both_modes() {
    for core in [false, true] {
        let sb = world(core);
        let result = sb.cli(&["integrations", "refresh", "--json"]);
        assert_eq!(result.code, 0, "{result:?}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&result.stdout).unwrap(),
            json!([])
        );
        let install = sb.cli(&["install", "codex", "--no-mcp"]);
        assert_eq!(install.code, 0, "{install:?}");
        let refreshed = sb.cli(&["integrations", "refresh", "--json"]);
        assert_eq!(refreshed.code, 0, "{refreshed:?}");
        let rows: serde_json::Value = serde_json::from_str(&refreshed.stdout).unwrap();
        assert!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["target"] == "codex"
                    && (r["state"] == "current" || r["state"] == "refreshed")),
            "{rows}"
        );
    }
}

fn executor_task_cwd_refusal(core: bool, args: &[&str], migration_eligible: bool) {
    let mut sb = world(core);
    // Sandbox children have a cleared environment: role and all grants are unset.
    let cwd = sb
        .pacer_home()
        .join("worktrees/repo/t-20261214-054013-b028");
    fs::create_dir_all(&cwd).unwrap();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_TEST_SERVICE_WAIT_MS", "100");
    // A missing refusal must fail promptly instead of starting the fake core's listener.
    if core {
        sb.stub_script("owner-core", "#!/bin/sh\nexit 97\n");
        sb.set_env(
            "PACER_CORE_ARGV",
            &json!([sb.stubs_dir().join("owner-core")]).to_string(),
        );
    }
    let manager = sb.home().join("recording-manager");
    fs::create_dir_all(&manager).unwrap();
    fs::write(manager.join("record-calls"), "").unwrap();
    sb.set_env("PACER_TEST_SERVICE_ROOT", manager.to_str().unwrap());
    sb.set_env("PACER_TEST_SERVICE_LABEL", "com.pacer.test.c4executor");
    let owner = sb.pacer_home().join("owner.json");
    let before = b"{\"schema\":1,\"owner\":\"cli\",\"executable\":\"fixture\",\"at\":123}\n";
    if migration_eligible {
        let identifier = "dev.pacer.desktop.fixture";
        let app = sb.home().join("fixture.app");
        let cli = app.join("Contents/Resources/pacer");
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::write(&cli, "#!/bin/sh\nexit 97\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        sb.set_env("PACER_APP_PATH", app.to_str().unwrap());
        sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", identifier);
        let config = if cfg!(target_os = "macos") {
            sb.home().join("Library/Application Support")
        } else {
            let config = sb.home().join(".config");
            sb.set_env("XDG_CONFIG_HOME", config.to_str().unwrap());
            config
        }
        .join(identifier);
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("consent.json"), r#"{"keep":false}"#).unwrap();
        assert!(!owner.exists());
    } else {
        fs::write(&owner, before).unwrap();
    }
    let result = sb.cli_in(&cwd, args);
    assert_eq!(result.code, 2, "core={core}, {args:?}: {result:?}");
    assert_eq!(
        result.stderr.trim(),
        format!(
            "pacer {}: upgrades are not allowed from a delegated task",
            args[0]
        )
    );
    if migration_eligible {
        assert!(
            !owner.exists(),
            "core={core}, {args:?}: refusal must precede owner migration"
        );
    } else {
        assert_eq!(fs::read(&owner).unwrap(), before);
    }
    assert!(
        fs::read_to_string(manager.join("calls.log"))
            .unwrap_or_default()
            .is_empty()
    );
}

macro_rules! executor_cwd_case {
    ($name:ident, $core:expr, $args:expr) => {
        executor_cwd_case!($name, $core, $args, false);
    };
    ($name:ident, $core:expr, $args:expr, $migration_eligible:expr) => {
        #[test]
        fn $name() {
            executor_task_cwd_refusal($core, $args, $migration_eligible);
        }
    };
}
executor_cwd_case!(
    executor_task_cwd_install_core_off,
    false,
    &["service", "install"]
);
executor_cwd_case!(
    executor_task_cwd_restart_core_off,
    false,
    &["service", "restart"]
);
executor_cwd_case!(
    executor_task_cwd_uninstall_core_off,
    false,
    &["service", "uninstall"]
);
executor_cwd_case!(executor_task_cwd_update_core_off, false, &["update"]);
executor_cwd_case!(
    executor_task_cwd_install_core_on,
    true,
    &["service", "install"]
);
executor_cwd_case!(
    executor_task_cwd_restart_core_on,
    true,
    &["service", "restart"]
);
executor_cwd_case!(
    executor_task_cwd_uninstall_core_on,
    true,
    &["service", "uninstall"]
);
executor_cwd_case!(executor_task_cwd_update_core_on, true, &["update"]);

executor_cwd_case!(
    executor_task_cwd_migration_install_core_off,
    false,
    &["service", "install"],
    true
);
executor_cwd_case!(
    executor_task_cwd_migration_uninstall_core_off,
    false,
    &["service", "uninstall"],
    true
);
executor_cwd_case!(
    executor_task_cwd_migration_update_core_off,
    false,
    &["update"],
    true
);
executor_cwd_case!(
    executor_task_cwd_migration_install_core_on,
    true,
    &["service", "install"],
    true
);
executor_cwd_case!(
    executor_task_cwd_migration_uninstall_core_on,
    true,
    &["service", "uninstall"],
    true
);
executor_cwd_case!(
    executor_task_cwd_migration_update_core_on,
    true,
    &["update"],
    true
);

fn assert_no_secret_under(path: &std::path::Path, secret: &str) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        assert!(!path.file_name().unwrap().to_string_lossy().contains(secret));
        let kind = fs::symlink_metadata(&path).unwrap().file_type();
        if kind.is_dir() {
            assert_no_secret_under(&path, secret);
        } else if kind.is_file() {
            assert!(
                !fs::read(&path)
                    .unwrap()
                    .windows(secret.len())
                    .any(|bytes| bytes == secret.as_bytes()),
                "raw code found in {}",
                path.display()
            );
        }
    }
}

fn app_get(port: u16, path: &str, cookie: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: pacer_session={cookie}\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn open_print_stores_only_a_private_code_digest_and_redeems_once() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    for core in [false, true] {
        let mut sb = world(core);
        let opener_log = sb.home().join("opener.log");
        for tool in ["open", "xdg-open", "orca"] {
            sb.stub_script(
                tool,
                &format!(
                    "#!/bin/sh\necho called >> '{}'\nexit 97\n",
                    opener_log.display()
                ),
            );
        }
        let service = sb.serve();
        sb.set_env("PACER_PORT", &service.port.to_string());
        let result = sb.cli(&["open", "--print", "tasks/fixture"]);
        assert_eq!(result.code, 0, "{result:?}");
        let url = result.stdout.trim();
        assert!(url.starts_with(&format!("http://127.0.0.1:{}/app/auth?code=", service.port)));
        assert!(url.ends_with("#/sessions/fixture"));
        let code = url
            .split("code=")
            .nth(1)
            .unwrap()
            .split('#')
            .next()
            .unwrap();
        assert_eq!(result.stdout, format!("{url}\n"));
        assert!(!result.stderr.contains(code));
        assert!(!opener_log.exists(), "--print spawned an opener");
        // Includes HOME, PACER_HOME and the harness's stdout/stderr log files.
        assert_no_secret_under(sb.home().parent().unwrap(), code);
        let store = sb.pacer_home().join("app/codes.json");
        let bytes = fs::read_to_string(&store).unwrap();
        assert!(!bytes.contains(code));
        let rows: serde_json::Value = serde_json::from_str(&bytes).unwrap();
        assert_eq!(
            rows[0]["hash"],
            hex::encode(Sha256::digest(code.as_bytes()))
        );
        assert_eq!(
            fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!sb.pacer_home().join("app/sessions.json").exists());
        assert_eq!(
            fs::read_dir(sb.pacer_home().join("app")).unwrap().count(),
            1
        );
        // Exercise the service's actual redemption endpoint using the one-time URL.
        let request = format!(
            "GET /app/auth?code={code} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            service.port
        );
        let fetch = || {
            use std::io::{Read, Write};
            let mut stream = std::net::TcpStream::connect(("127.0.0.1", service.port)).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };
        let first = fetch().to_lowercase();
        assert!(first.contains("set-cookie:"), "{first}");
        assert!(!fetch().to_lowercase().contains("set-cookie:"));
        assert_no_secret_under(sb.home().parent().unwrap(), code);
        assert!(!opener_log.exists());
    }
}

#[test]
fn open_logout_revokes_a_valid_session_and_preserves_a_usable_outstanding_code() {
    use sha2::{Digest, Sha256};
    for core in [false, true] {
        let sb = world(core);
        let app = sb.pacer_home().join("app");
        fs::create_dir_all(&app).unwrap();
        let session = "a".repeat(64);
        let code = "b".repeat(64);
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let record = |value: &str| {
            json!([{"hash":hex::encode(Sha256::digest(value.as_bytes())), "expiresAt":expiry}])
                .to_string()
        };
        fs::write(app.join("sessions.json"), record(&session)).unwrap();
        let codes = record(&code);
        fs::write(app.join("codes.json"), &codes).unwrap();
        let service = sb.serve();
        assert!(app_get(service.port, "/app/", &session).starts_with("HTTP/1.1 200"));
        let result = sb.cli(&["open", "--logout"]);
        assert_eq!(result.code, 0, "{result:?}");
        assert_eq!(result.stdout.trim(), "Signed out of the pacer app.");
        assert_eq!(
            fs::read_to_string(app.join("sessions.json")).unwrap(),
            "[]\n"
        );
        assert_eq!(fs::read_to_string(app.join("codes.json")).unwrap(), codes);
        assert!(app_get(service.port, "/app/", &session).starts_with("HTTP/1.1 401"));
        let redemption = app_get(service.port, &format!("/app/auth?code={code}"), "");
        assert!(redemption.to_lowercase().contains("set-cookie:"));
    }
}

#[test]
fn desktop_update_validates_flags_and_uses_the_native_service() {
    let mut sb = world(false);
    for (args, message) in [
        (vec!["status"], "--installation requires"),
        (
            vec!["status", "--installation", "fixture", "--revision", "1"],
            "status accepts only",
        ),
        (
            vec!["restart", "--installation", "fixture"],
            "restart requires",
        ),
        (
            vec!["configure", "--installation", "fixture"],
            "configure requires",
        ),
        (
            vec![
                "check",
                "--installation",
                "fixture",
                "--revision",
                "9007199254740992",
            ],
            "non-negative integer",
        ),
        (
            vec!["status", "--installation", "fixture", "--json", "--json"],
            "unknown or repeated",
        ),
    ] {
        let mut argv = vec!["desktop-update"];
        argv.extend(args);
        let result = sb.cli(&argv);
        assert_eq!(result.code, 2, "{result:?}");
        assert!(result.stderr.contains(message), "{result:?}");
    }
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let result = sb.cli(&[
        "desktop-update",
        "status",
        "--installation",
        "fixture",
        "--json",
    ]);
    // ADR 0034 and ADR 0036: the app updates itself, so the status is idle and app-managed.
    assert_eq!(result.code, 0, "{result:?}");
    assert!(result.stdout.contains("\"phase\":\"idle\""), "{result:?}");
    assert!(result.stdout.contains("\"app_managed\""), "{result:?}");
    let result = sb.cli(&["desktop-update", "adopt", "--installation", "fixture"]);
    assert_eq!(
        result.code, 69,
        "the adopt verb stays unavailable with the core off: {result:?}"
    );
}

#[test]
fn ts_adoption_spelling_still_forwards_until_s4_13() {
    let sb = world(false);
    for action in ["adopt", "adopt-cancel", "adoptCancel"] {
        assert_eq!(
            sb.cli(&["desktop-update", action, "--installation", "fixture"])
                .code,
            69
        );
    }
}
