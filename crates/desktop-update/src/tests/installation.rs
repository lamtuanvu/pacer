#![allow(clippy::unwrap_used)]
use super::*;
use std::fs;

struct Fixture {
    _root: tempfile::TempDir,
    app: PathBuf,
    context: Context,
}

fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    }
}

fn executable(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn registration(executable: &Path, home: &Path, pacer_home: &Path, label: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array><string>{}</string><string>serve</string></array>
  <key>EnvironmentVariables</key><dict>
    <key>HOME</key><string>{}</string>
    <key>PACER_HOME</key><string>{}</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
</dict>
</plist>
"#,
        executable.display(),
        home.display(),
        pacer_home.display()
    )
}

/// A fixture bundle and its registration, all under one temp directory.
fn fixture(managed: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let home = base.join("home");
    let pacer_home = home.join(".pacer");
    fs::create_dir_all(&pacer_home).unwrap();
    fs::set_permissions(&pacer_home, fs::Permissions::from_mode(0o700)).unwrap();
    let app = base.join("apps/Fixture.app");
    let release = json!({
        "schema": 1, "bundleId": IDENTIFIERS.app, "version": "1.0.0", "arch": arch(),
        "protocolMajors": [3], "admissionProtocol": 1, "rollbackCompatible": true,
        "nativeTransportAbi": 1,
    });
    fs::create_dir_all(app.join("Contents/Resources")).unwrap();
    fs::write(app.join(BUNDLE_RELEASE_PATH), release.to_string()).unwrap();
    fs::write(
        app.join("Contents/Info.plist"),
        format!(
            "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{}</string><key>CFBundleShortVersionString</key><string>1.0.0</string><key>CFBundleExecutable</key><string>pacer</string></dict></plist>",
            IDENTIFIERS.app
        ),
    )
    .unwrap();
    for part in [
        "Contents/MacOS/pacer",
        BUNDLED_CLI_PATH,
        BUNDLED_HELPER_PATH,
    ] {
        executable(&app.join(part));
    }
    let service = if managed {
        app.join(BUNDLED_CLI_PATH)
    } else {
        let standalone = base.join("bin/pacer");
        executable(&standalone);
        standalone
    };
    let context = Context {
        home: home.clone(),
        pacer_home: pacer_home.clone(),
        port: None,
        label: "dev.pacer.test.label".into(),
    };
    let plist = context.registration_path(&home);
    fs::create_dir_all(plist.parent().unwrap()).unwrap();
    fs::write(
        &plist,
        registration(&service, &home, &pacer_home, &context.label),
    )
    .unwrap();
    Fixture {
        _root: root,
        app,
        context,
    }
}

#[test]
fn a_managed_installation_inspects_with_a_stable_id() {
    let f = fixture(true);
    let first = inspect(&f.context, &f.app).unwrap();
    assert_eq!(first.ownership, Ownership::Managed);
    assert_eq!(first.version, "1.0.0");
    assert_eq!(first.port, DEFAULT_PORT);
    assert_eq!(inspect(&f.context, &f.app).unwrap(), first);
    verify(&f.context, &first).unwrap();
}

#[test]
fn a_standalone_service_is_attached_and_has_another_id() {
    let f = fixture(false);
    let attached = inspect(&f.context, &f.app).unwrap();
    assert_eq!(attached.ownership, Ownership::Attached);
    // Pointing the registration at the bundled CLI makes the same bundle managed, a new id.
    let plist = f.context.registration_path(&f.context.home);
    let text = fs::read_to_string(&plist).unwrap();
    let standalone = f.app.parent().unwrap().parent().unwrap().join("bin/pacer");
    let bundled = f.app.join(BUNDLED_CLI_PATH);
    fs::write(
        &plist,
        text.replace(&*standalone.to_string_lossy(), &bundled.to_string_lossy()),
    )
    .unwrap();
    let managed = inspect(&f.context, &f.app).unwrap();
    assert_eq!(managed.ownership, Ownership::Managed);
    assert_ne!(managed.id, attached.id);
}

#[test]
fn group_writable_payloads_links_and_foreign_registrations_are_refused() {
    let f = fixture(true);
    fs::set_permissions(
        f.app.join(BUNDLED_HELPER_PATH),
        fs::Permissions::from_mode(0o775),
    )
    .unwrap();
    assert!(inspect(&f.context, &f.app).is_err());

    let f = fixture(true);
    let helper = f.app.join(BUNDLED_HELPER_PATH);
    fs::remove_file(&helper).unwrap();
    std::os::unix::fs::symlink(f.app.join(BUNDLED_CLI_PATH), &helper).unwrap();
    assert!(inspect(&f.context, &f.app).is_err());

    let f = fixture(true);
    let mut other = f.context.clone();
    other.port = Some("9999".into());
    assert!(inspect(&other, &f.app).is_err());

    let f = fixture(true);
    assert!(inspect(&f.context, Path::new("relative/Fixture.app")).is_err());
}

#[test]
fn a_changed_installation_fails_verification() {
    let f = fixture(true);
    let first = inspect(&f.context, &f.app).unwrap();
    let release = f.app.join(BUNDLE_RELEASE_PATH);
    let text = fs::read_to_string(&release)
        .unwrap()
        .replace("1.0.0", "1.0.1");
    fs::write(&release, text).unwrap();
    // Info.plist still says 1.0.0: inspection itself refuses the mismatch.
    assert!(verify(&f.context, &first).is_err());
}

#[test]
fn the_plist_reader_accepts_only_the_strict_subset() {
    assert!(
        parse_plist_dictionary("<plist><dict><key>a</key><string>x</string></dict></plist>")
            .is_some()
    );
    for bad in [
        "<plist><dict><key>a</key><string>x</string><key>a</key><string>y</string></dict></plist>",
        "<plist><dict><key>a</key><real>1.5</real></dict></plist>",
        "<plist><dict><key>a</key><string>&bogus;</string></dict></plist>",
        "<plist><array></array></plist>",
        "<plist><dict></dict></plist>trailing",
    ] {
        assert!(parse_plist_dictionary(bad).is_none(), "{bad}");
    }
    let f = fixture(true);
    let text = fs::read_to_string(f.context.registration_path(&f.context.home)).unwrap();
    assert!(parse_registration(&text, &f.context.label).is_some());
    assert!(parse_registration(&text, "another.label").is_none());
    let extra = text.replace(
        "<key>RunAtLoad</key>",
        "<key>Sockets</key><dict></dict><key>RunAtLoad</key>",
    );
    assert!(parse_registration(&extra, &f.context.label).is_none());
}

#[test]
fn release_metadata_must_declare_the_supported_protocols() {
    let good = json!({
        "schema": 1, "bundleId": IDENTIFIERS.app, "version": "1.0.0", "arch": "aarch64",
        "protocolMajors": [3], "admissionProtocol": 1, "rollbackCompatible": true,
        "nativeTransportAbi": 1, "cliLayout": "paired",
    });
    assert!(parse_bundle_release(&good).unwrap().paired);
    for (key, value) in [
        ("admissionProtocol", json!(2)),
        ("rollbackCompatible", json!(false)),
        ("bundleId", json!("dev.other")),
        ("protocolMajors", json!([])),
        ("cliLayout", json!("split")),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(parse_bundle_release(&bad).is_err(), "{key}");
    }
}
