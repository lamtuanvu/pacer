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
        let config = sb.home().join(".codex/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let original = "# user comment\nmodel = \"fixture-model\"\n";
        fs::write(&config, original).unwrap();
        let owner = json!({"schema":1,"owner":"cli","executable":config,"at":123});
        let owner_path = sb.pacer_home().join("owner.json");
        fs::write(&owner_path, owner.to_string()).unwrap();
        let install = sb.cli(&["install", "codex", "--no-mcp"]);
        assert_eq!(install.code, 0, "{core}: {install:?}");
        assert!(sb.home().join(".codex/skills/pacer/SKILL.md").exists());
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

#[test]
fn executor_update_is_refused_without_effects() {
    let mut sb = world(false);
    sb.set_env("PACER_ROLE", "executor");
    let result = sb.cli(&["update"]);
    assert_eq!(result.code, 2, "{result:?}");
}

#[test]
fn open_print_stores_only_a_private_code_digest_and_redeems_once() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let mut sb = world(false);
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
}

#[test]
fn open_logout_clears_sessions_without_a_service_or_a_new_code() {
    let sb = world(false);
    let app = sb.pacer_home().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("sessions.json"), "[]").unwrap();
    fs::write(app.join("codes.json"), "[]").unwrap();
    let result = sb.cli(&["open", "--logout"]);
    assert_eq!(result.code, 0, "{result:?}");
    assert_eq!(result.stdout.trim(), "Signed out of the pacer app.");
    assert_eq!(
        fs::read_to_string(app.join("sessions.json")).unwrap(),
        "[]\n"
    );
    assert_eq!(fs::read_to_string(app.join("codes.json")).unwrap(), "[]");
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
    assert_eq!(result.code, 2, "{result:?}");
    assert!(
        result
            .stderr
            .contains("Verified desktop update connection is unavailable"),
        "{result:?}"
    );
    let result = sb.cli(&["desktop-update", "adopt", "--installation", "fixture"]);
    assert_eq!(
        result.code, 69,
        "S4.13 remains unavailable with the core off: {result:?}"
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
