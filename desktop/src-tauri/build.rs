#[path = "src/fixture_policy.rs"]
#[allow(dead_code)]
mod fixture_policy;
#[path = "src/trust_config.rs"]
mod trust_config;

fn main() {
    // cargo build (including direct builds outside the Tauri CLI) must bundle fresh assets.
    let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=../../app/src");
    println!("cargo:rerun-if-changed=../../app/index.html");
    println!("cargo:rerun-if-changed=../../app/build.ts");
    println!("cargo:rerun-if-changed=../../app/tray.html");
    println!("cargo:rerun-if-changed=../../app/tokens-gen.ts");
    println!("cargo:rerun-if-changed=../../app/xterm-csp.ts");
    println!("cargo:rerun-if-changed=../ui");
    println!("cargo:rerun-if-changed=../../plugins/orca-panel");
    stage_orca_panel(&root);
    let status = std::process::Command::new("bun").args(["app/build.ts", "--desktop-only", "--no-embed"]).current_dir(root.join("../..")).status().expect("Bun is required to build the desktop UI");
    assert!(status.success(), "Desktop UI build failed");
    // Capture diagnostics must not raise the shell's existing macOS deployment floor.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
        build_permission_helper();
    }
    println!("cargo:rerun-if-env-changed=PACER_OTA_PUBLIC_KEY");
    println!("cargo:rerun-if-env-changed=PACER_APPLE_TEAM_ID");
    println!("cargo:rerun-if-env-changed=PACER_SIGNING_CERT_SHA1");
    println!("cargo:rerun-if-env-changed=PACER_OTA_FIXTURE_POLICY");
    println!("cargo:rerun-if-env-changed=PACER_UPDATE_FIXTURE_FEED");
    let production = std::env::var_os("CARGO_FEATURE_OTA_PRODUCTION").is_some();
    let fixture = std::env::var_os("CARGO_FEATURE_OTA_FIXTURE").is_some();
    assert!(
        !(production && fixture),
        "ota-production and ota-fixture are mutually exclusive"
    );
    if production {
        assert_eq!(
            std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
            Ok("macos"),
            "Production OTA requires macOS"
        );
        let key = std::env::var("PACER_OTA_PUBLIC_KEY")
            .expect("Production OTA requires PACER_OTA_PUBLIC_KEY");
        let pin = |name| std::env::var(name).ok().filter(|v: &String| !v.is_empty());
        let team = pin("PACER_APPLE_TEAM_ID");
        let cert = pin("PACER_SIGNING_CERT_SHA1");
        trust_config::validate_key(&key).expect("Invalid public OTA key");
        trust_config::validate_signers(team.as_deref(), cert.as_deref()).expect(
            "Production OTA requires a valid PACER_APPLE_TEAM_ID and/or PACER_SIGNING_CERT_SHA1",
        );
        println!("cargo:rustc-env=PACER_OTA_PUBLIC_KEY={key}");
        if let Some(team) = team {
            println!("cargo:rustc-env=PACER_APPLE_TEAM_ID={team}");
        }
        if let Some(cert) = cert {
            println!("cargo:rustc-env=PACER_SIGNING_CERT_SHA1={cert}");
        }
    }
    if fixture {
        assert_eq!(
            std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
            Ok("macos"),
            "Native OTA fixtures require macOS"
        );
        let key = std::env::var("PACER_OTA_PUBLIC_KEY")
            .expect("Fixture OTA requires a disposable public key");
        trust_config::validate(&key, "FIXTURE000").expect("Invalid fixture public key");
        let policy = std::env::var("PACER_OTA_FIXTURE_POLICY")
            .expect("Fixture OTA requires a compile-time harness lease");
        assert!(
            !policy.contains(['\r', '\n']),
            "Fixture policy must be one JSON line"
        );
        fixture_policy::FixturePolicy::parse(&policy)
            .expect("Invalid fixture lease")
            .validate_build(&key)
            .expect("Fixture lease is not a private build or prepared sandbox");
        println!("cargo:rustc-env=PACER_OTA_PUBLIC_KEY={key}");
        println!("cargo:rustc-env=PACER_OTA_FIXTURE_POLICY={policy}");
        // The new updater's feed for this lease: loopback HTTP only, fixed at build time.
        if let Ok(feed) = std::env::var("PACER_UPDATE_FIXTURE_FEED") {
            assert!(
                feed.starts_with("http://127.0.0.1:") && !feed.contains(['\r', '\n', ' ']),
                "The fixture update feed must be a loopback HTTP address"
            );
            println!("cargo:rustc-env=PACER_UPDATE_FIXTURE_FEED={feed}");
        }
    }
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "service_call",
            "service_hello",
            "service_snapshot",
            "service_events",
            "stream_cancel",
            "stream_ack",
            "assistant_turn_stream",
            "task_log_follow",
            "attachment_upload",
            "canvas_report_upload",
            "attachment_list",
            "attachment_read",
            "attachment_delete",
            "terminal_attach",
            "terminal_send",
            "terminal_resize",
            "terminal_take",
            "terminal_release",
            "terminal_focus",
            "terminal_detach",
            "terminal_ack",
            "client_control",
            "setLaunchAtLogin",
            "setTheme",
            "notifyRoute",
            "menu_set_enabled",
            "tray_resize",
            "tray_open",
            "tray_hide",
            "tray_login_item",
            "app_quit",
            "session_expired",
            "session_ready",
            "desktop_version",
            "rounded_window_supported",
            "native_titlebar_supported",
            "desktop_update_connection",
            "takeover_open",
            "service_move_retry",
            "native_validation_setup",
            "app_update_state",
            "app_update_check",
            "app_update_install",
            "app_update_configure",
            "app_update_download_page",
            "windowMinimize",
            "windowToggleMaximize",
            "windowClose",
            "open_system_settings",
        ]),
    ))
    .expect("build desktop shell");
}

/// Stage runtime Orca panel files (no `*.test.ts`) for `Contents/Resources/orca-panel`.
fn stage_orca_panel(root: &std::path::Path) {
    use std::fs;
    use std::path::Path;
    let src = root.join("../../plugins/orca-panel");
    let dest = root.join("orca-panel");
    if dest.exists() {
        fs::remove_dir_all(&dest).expect("clear staged orca-panel");
    }
    fs::create_dir_all(dest.join("src")).expect("orca-panel src");
    for name in ["orca-plugin.json", "README.md"] {
        fs::copy(src.join(name), dest.join(name)).unwrap_or_else(|e| panic!("copy {name}: {e}"));
    }
    let src_dir = src.join("src");
    for entry in fs::read_dir(&src_dir).expect("read plugins/orca-panel/src") {
        let entry = entry.expect("orca-panel src entry");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".test.ts") {
            continue;
        }
        if name.ends_with(".ts") || name == "panel.html" {
            fs::copy(entry.path(), dest.join("src").join(name.as_ref()))
                .unwrap_or_else(|e| panic!("copy src/{name}: {e}"));
        }
    }
    assert!(
        Path::new(&dest.join("orca-plugin.json")).is_file(),
        "staged orca-panel missing orca-plugin.json"
    );
}

fn build_permission_helper() {
    use std::{env, path::PathBuf, process::Command};
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let sources = [
        root.join("../native/permission-chip.swift"),
        root.join("../native/permission-setup-main.swift"),
    ];
    for source in &sources {
        println!("cargo:rerun-if-changed={}", source.display());
    }
    let target = env::var("TARGET").expect("Rust target");
    let arch = if target.starts_with("aarch64-") {
        "arm64"
    } else if target.starts_with("x86_64-") {
        "x86_64"
    } else {
        panic!("Unsupported macOS permission helper architecture");
    };
    let directory = root.join("binaries");
    std::fs::create_dir_all(&directory).expect("sidecar directory");
    let output = directory.join(format!("pacer-permission-setup-{target}"));
    let temporary = output.with_extension(format!("tmp-{}", std::process::id()));
    let compiled = Command::new("/usr/bin/swiftc")
        .arg("-parse-as-library")
        .arg("-O")
        .arg("-target")
        .arg(format!("{arch}-apple-macosx11.0"))
        .args(&sources)
        .arg("-o")
        .arg(&temporary)
        .output()
        .expect("Swift compiler is required for the macOS permission helper");
    assert!(compiled.status.success(), "permission helper compile failed: {}", String::from_utf8_lossy(&compiled.stderr));
    let signed = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--identifier", "dev.pacer.permission-setup"])
        .arg(&temporary)
        .output()
        .expect("codesign permission helper");
    assert!(signed.status.success(), "permission helper signing failed: {}", String::from_utf8_lossy(&signed.stderr));
    std::fs::rename(&temporary, &output).expect("stage permission helper");
    println!("cargo:rustc-env=PACER_PERMISSION_HELPER={}", output.display());
}
