//! S4.17: a recorded TS installation upgraded by the actual old updater, with Fake only.
#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const LABEL: &str = "com.pacer.test.ts-upgrade";
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/ts-install")
}
fn text(sb: &Sandbox, bin: &Path, name: &str, port: u16) -> String {
    fs::read_to_string(fixtures().join(name))
        .unwrap()
        .replace(
            "\"$AT\"",
            &(SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                - 60)
                .to_string(),
        )
        .replace("$PACER_HOME", sb.pacer_home().to_str().unwrap())
        .replace("$HOME", sb.home().to_str().unwrap())
        .replace("$BIN", bin.parent().unwrap().to_str().unwrap())
        .replace(
            "$APP",
            sb.scratch("apps").join("fixture.app").to_str().unwrap(),
        )
        .replace("$LABEL", LABEL)
        .replace("$PORT", &port.to_string())
}
fn script(p: &Path, bytes: &[u8]) {
    fs::write(p, bytes).unwrap();
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
}
fn seed(sb: &Sandbox, bin: &Path, port: u16) -> Vec<(PathBuf, Vec<u8>)> {
    let undo = sb.pacer_home().join("undo/claude-code");
    fs::create_dir_all(&undo).unwrap();
    for dir in [sb.pacer_home(), sb.pacer_home().join("undo"), undo.clone()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::create_dir_all(sb.home().join(".claude")).unwrap();
    fs::set_permissions(sb.home().join(".claude"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(sb.pacer_home().join("desktop-updates")).unwrap();
    fs::set_permissions(
        sb.pacer_home().join("desktop-updates"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let files = [
        (
            sb.pacer_home().join("desktop-updates/ts-fixture.json"),
            "desktop-record.json",
        ),
        (
            sb.pacer_home().join("install-manifest.json"),
            "install-manifest.json",
        ),
        (sb.pacer_home().join("owner.json"), "owner-cli.json"),
        (undo.join("meta.json"), "undo-meta.json"),
        (undo.join("f-0"), "settings.before.json"),
        (
            sb.home().join(".claude/settings.json"),
            "settings.after.json",
        ),
    ];
    let mut saved = Vec::new();
    for (path, name) in files {
        let bytes = text(sb, bin, name, port).into_bytes();
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        saved.push((path, bytes));
    }
    let db = sb.pacer_home().join("desktop-updates/admission.sqlite");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(&text(sb, bin, "admission.sql", port))
        .unwrap();
    conn.execute(
        "INSERT INTO admission (id, state) VALUES (1, ?)",
        [text(sb, bin, "admission-state.json", port)],
    )
    .unwrap();
    drop(conn);
    fs::set_permissions(db, fs::Permissions::from_mode(0o600)).unwrap();
    saved
}
fn world() -> (Sandbox, PathBuf, PathBuf) {
    let mut sb = Sandbox::new(Opts::core_off());
    let bin = sb.use_install_copy();
    let manager = sb.scratch("manager");
    sb.set_env("PACER_INSTALL_DIR", bin.parent().unwrap().to_str().unwrap());
    sb.set_env("PACER_BIN", bin.to_str().unwrap());
    sb.set_env("PACER_TEST_SERVICE_LABEL", LABEL);
    sb.set_env("PACER_TEST_SERVICE_ROOT", manager.to_str().unwrap());
    sb.set_env("PACER_TEST_SERVICE_WAIT_MS", "1000");
    sb.set_env("PACER_REFUSE_REAL_SIGNING", "1");
    for tool in [
        "launchctl",
        "systemctl",
        "security",
        "codesign",
        "claude",
        "codex",
        "opencode",
        "cursor-agent",
    ] {
        sb.stub_script(
            tool,
            "#!/bin/sh\necho unexpected >> \"$HOME/unexpected-tools\"\nexit 97\n",
        );
    }
    (sb, bin, manager)
}

#[test]
fn old_bridge_installs_rust_only_then_first_start_preserves_ts_data_and_undo() {
    bridge_upgrade(false);
}

#[test]
fn old_bridge_no_reinstall_preserves_ts_data_and_undo() {
    bridge_upgrade(true);
}

fn bridge_upgrade(no_reinstall: bool) {
    let (mut sb, bin, manager) = world();
    let saved = seed(&sb, &bin, 0);
    if no_reinstall {
        sb.set_env("TS_UPGRADE_NO_REINSTALL", "1");
    }
    let events_path = sb.scratch("observed").join("orchestration.json");
    sb.set_env("TS_UPGRADE_EVENTS", events_path.to_str().unwrap());
    // A private service supplies real health. Fake models activation only, never spawns a job.
    let mut service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    fs::write(manager.join("pid"), service.pid.to_string()).unwrap();
    fs::create_dir_all(manager.join("jobs")).unwrap();
    let plist = sb
        .home()
        .join(format!("Library/LaunchAgents/{LABEL}.plist"));
    let unit = sb
        .home()
        .join(format!(".config/systemd/user/{LABEL}.service"));
    for (path, name) in [
        (&plist, "service-darwin.plist"),
        (&unit, "service-linux.service"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text(&sb, &bin, name, service.port)).unwrap();
    }
    let registration = if cfg!(target_os = "macos") {
        &plist
    } else {
        &unit
    };
    fs::write(
        manager.join(format!("jobs/{LABEL}.json")),
        json!({"loaded":true,"running":true,"pid":service.pid,"file":registration}).to_string(),
    )
    .unwrap();
    let rust = fs::read(&bin).unwrap();
    let version = sb
        .cli(&["--version"])
        .stdout
        .trim()
        .trim_start_matches("pacer ")
        .to_owned();
    let feed = sb.scratch("feed");
    let release = feed.join(&version);
    fs::create_dir_all(&release).unwrap();
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let file = format!("pacer-{os}-{arch}");
    let hash = format!("{:x}", Sha256::digest(&rust));
    fs::write(release.join(&file), &rust).unwrap();
    fs::write(release.join("manifest.json"), json!({"version":version,"assets":[{"os":os,"arch":arch,"file":file,"size":rust.len(),"sha256":hash}]}).to_string()).unwrap();
    fs::write(release.join("SHA256SUMS"), format!("{hash}  {file}\n")).unwrap();
    sb.set_env("PACER_RELEASE_BASE", &format!("file://{}", feed.display()));
    sb.set_env("TS_UPGRADE_VERSION", &version);
    let snapshot = sb.scratch("observed").join("core");
    sb.set_env("TS_UPGRADE_CORE_SNAPSHOT", snapshot.to_str().unwrap());
    let bun = std::env::var("PACER_ACCEPTANCE_BUN")
        .unwrap_or_else(|_| panic!("set PACER_ACCEPTANCE_BUN to the Bun executable"));
    // Recorded pair layout, reconstructed rather than copied from any installed release.
    let core = bin.with_file_name("pacer-core");
    let old_core = format!(
        "#!/bin/sh\n[ \"$1\" = update ] || {{ echo core-executed >> \"$HOME/unexpected-tools\"; exit 98; }}\nexec '{}' '{}'\n",
        bun,
        fixtures().join("bridge.ts").display()
    );
    script(&core, old_core.as_bytes());
    let old = b"#!/bin/sh\nexec \"$0-core\" \"$@\"\n";
    // Rename so the service's mapped Rust executable is never modified in place.
    let old_file = bin.with_file_name("old-launcher");
    script(&old_file, old);
    fs::rename(old_file, &bin).unwrap();
    let out = sb.cli(&["update"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("restarted pacer serve"), "{out:?}");
    if no_reinstall {
        assert!(!out.stdout.contains("WARNING"), "{out:?}");
    } else {
        // This legacy record lacks a resolvable folder. The real refresh must report
        // its conflict, preserve custom settings/undo and still reach TS restart.
        assert!(
            out.stdout.contains(
                "claude-code: conflict: recorded integration folder cannot be established"
            ),
            "{out:?}"
        );
        assert!(
            !out.stdout.contains("could not refresh integrations"),
            "{out:?}"
        );
    }
    let orchestration: Vec<String> =
        serde_json::from_slice(&fs::read(events_path).unwrap()).unwrap();
    assert_eq!(
        orchestration.last().unwrap(),
        "manager-restart",
        "{orchestration:?}"
    );
    if no_reinstall {
        assert!(!orchestration.contains(&"refresh".into()));
    } else {
        assert_eq!(
            &orchestration[..3],
            &["refresh", "integrations refresh --json", "restart-decision"]
        );
    }
    assert_eq!(fs::read(&bin).unwrap(), rust);
    assert_eq!(fs::read(bin.with_extension("bak")).unwrap(), old);
    assert_eq!(fs::read(snapshot).unwrap(), old_core.as_bytes());
    let events = fs::read_to_string(manager.join("events.log")).unwrap();
    assert!(events.contains("restart"), "{events}");
    let status = sb.cli(&["service", "status", "--json"]);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    assert_eq!(status["healthy"], true, "{status}");
    assert!(service.terminate(Duration::from_secs(10)).is_some());
    let mut replacement = sb.serve();
    assert_modes_and_admission(&sb);
    for (path, bytes) in &saved {
        assert_eq!(
            &fs::read(path).unwrap(),
            bytes,
            "TS data changed on first start"
        );
    }
    assert!(replacement.terminate(Duration::from_secs(10)).is_some());
    let replacement = sb.serve();
    assert!(
        !core.exists(),
        "first Rust-only start removes standalone companion"
    );
    for (path, bytes) in saved {
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "TS data changed on upgrade"
        );
    }
    assert_modes_and_admission(&sb);
    let record = pacer_desktop_update::record::read(&sb.pacer_home(), "ts-fixture").unwrap();
    assert_eq!(record.revision, 0);
    assert_eq!(record.phase, pacer_desktop_update::record::Phase::Idle);
    assert!(pacer_admission::has_reservation(&sb.pacer_home(), "tx-ts-existing").unwrap());
    assert_eq!(pacer_admission::lease_count(&sb.pacer_home()).unwrap(), 1);
    pacer_admission::release(&sb.pacer_home(), "tx-ts-existing").unwrap();
    // Explicitly retire the historical work only after checking it survived both starts.
    assert_eq!(
        fs::metadata(sb.home().join(".claude/settings.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let db = rusqlite::Connection::open(sb.pacer_home().join("desktop-updates/admission.sqlite"))
        .unwrap();
    db.execute(
        "UPDATE admission SET state = json_set(state, '$.leases', json('[]')) WHERE id = 1",
        [],
    )
    .unwrap();
    drop(db);
    assert!(
        pacer_admission::reserve(&sb.pacer_home(), "tx-ts-upgrade", &[])
            .unwrap()
            .reserved
    );
    pacer_admission::release(&sb.pacer_home(), "tx-ts-upgrade").unwrap();
    let undone = sb.http(
        &replacement,
        "agent.undo",
        json!({"agent":"claude-code","consent":true,"preview_revision":"rev-ts-upgrade"}),
    );
    assert_eq!(undone.status, 200, "{}", undone.body);
    assert_eq!(
        fs::read(sb.home().join(".claude/settings.json")).unwrap(),
        fs::read(fixtures().join("settings.before.json")).unwrap()
    );
    assert!(!sb.home().join("unexpected-tools").exists());
    assert!(!sb.marker_present());
}

#[test]
fn recorded_desktop_owner_defers_without_touching_pair_or_state() {
    let (sb, bin, manager) = world();
    let saved = seed(&sb, &bin, 4319);
    let owner = text(&sb, &bin, "owner-desktop.json", 4319);
    fs::write(sb.pacer_home().join("owner.json"), &owner).unwrap();
    let old = fs::read(&bin).unwrap();
    let out = sb.cli(&["update"]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.stderr.contains("managed by the pacer app"), "{out:?}");
    assert_eq!(fs::read(&bin).unwrap(), old);
    assert!(!manager.join("events.log").exists());
    for (path, bytes) in saved {
        if path.ends_with("owner.json") {
            assert_eq!(fs::read(path).unwrap(), owner.as_bytes());
        } else {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
    }
}

fn assert_modes_and_admission(sb: &Sandbox) {
    assert_eq!(
        fs::metadata(sb.home().join(".claude"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    for name in ["", "undo", "undo/claude-code", "desktop-updates"] {
        assert_eq!(
            fs::metadata(sb.pacer_home().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "{name}"
        );
    }
    for name in [
        "install-manifest.json",
        "owner.json",
        "undo/claude-code/meta.json",
        "undo/claude-code/f-0",
        "desktop-updates/ts-fixture.json",
        "desktop-updates/admission.sqlite",
    ] {
        assert_eq!(
            fs::metadata(sb.pacer_home().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "{name}"
        );
    }
    assert_eq!(
        fs::metadata(sb.home().join(".claude/settings.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let db = rusqlite::Connection::open(sb.pacer_home().join("desktop-updates/admission.sqlite"))
        .unwrap();
    let state: String = db
        .query_row("SELECT state FROM admission WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    let expected: Value =
        serde_json::from_str(&fs::read_to_string(fixtures().join("admission-state.json")).unwrap())
            .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&state).unwrap(), expected);
}
