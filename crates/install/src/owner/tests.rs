#![allow(clippy::unwrap_used)]
use super::*;
use crate::testkit::world;

const FIXTURE: &str = include_str!("../../../../test/fixtures/install/owner.canonical.json");
const DESKTOP_SOURCE: &str = include_str!("../../../../desktop/src-tauri/src/owner.rs");

#[test]
fn the_cli_renders_the_shared_fixture_byte_for_byte() {
    assert_eq!(
        render(Owner::Cli, "/usr/local/bin/pacer", 1_700_000_000),
        FIXTURE
    );
}

#[test]
fn the_cli_parses_the_shared_fixture() {
    assert_eq!(
        parse(FIXTURE.as_bytes()),
        Some(OwnerRecord {
            owner: Owner::Cli,
            executable: "/usr/local/bin/pacer".into(),
            at: 1_700_000_000
        })
    );
}

#[test]
fn the_desktop_reader_tests_carry_the_same_literal() {
    // The desktop tests parse this exact string; when either side changes, this fails.
    let escaped = FIXTURE.replace('"', "\\\"").replace('\n', "\\n");
    assert!(
        DESKTOP_SOURCE.contains(&escaped),
        "desktop owner.rs no longer carries the shared fixture"
    );
}

#[test]
fn a_fractional_at_reads_as_its_floor_and_a_negative_one_is_no_record() {
    let record =
        parse(br#"{"schema":1,"owner":"cli","executable":"/x","at":1700000000.9}"#).unwrap();
    assert_eq!(record.at, 1_700_000_000);
}

#[test]
fn a_record_the_desktop_would_refuse_is_no_record() {
    for bad in [
        r#"{"schema":2,"owner":"cli","executable":"/x","at":1}"#,
        r#"{"schema":1,"owner":"nobody","executable":"/x","at":1}"#,
        r#"{"schema":1,"owner":"cli","executable":"rel","at":1}"#,
        r#"{"schema":1,"owner":"cli","executable":"/x","at":-1}"#,
        "not json",
        "",
    ] {
        assert_eq!(parse(bad.as_bytes()), None, "{bad}");
    }
    // A compact record, as the desktop writes it, parses.
    assert!(parse(br#"{"schema":1,"owner":"desktop","executable":"/a/b","at":7}"#).is_some());
}

#[test]
fn write_is_private_atomic_and_leaves_no_temp_files() {
    let w = world();
    fs::remove_dir_all(&w.roots.pacer_home).unwrap();
    write_owner(
        &w.guard,
        &w.roots,
        Owner::Desktop,
        "/Applications/x.app/Contents/Resources/pacer",
        42,
    )
    .unwrap();
    let path = w.roots.owner_file();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&w.roots.pacer_home)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(read_owner(&w.roots).unwrap().owner, Owner::Desktop);
    assert_eq!(fs::read_dir(&w.roots.pacer_home).unwrap().count(), 1);
}

#[test]
fn a_write_to_the_real_data_home_is_refused() {
    let w = world();
    let real = crate::guard::RealInstall::at(&w.dir.path().join("home"));
    let guard = Guard::new(real, false);
    // `home/.pacer` is now a protected path: this roots value points at it.
    let error = write_owner(&guard, &w.roots, Owner::Cli, "/x/pacer", 1).unwrap_err();
    assert!(error.to_string().contains("real pacer install"), "{error}");
    assert!(!w.roots.owner_file().exists());
}

#[test]
fn the_cli_claims_an_absent_or_own_record_but_never_a_desktop_one() {
    let w = world();
    let exe = w.roots.bin_dir.join("pacer");
    fs::write(&exe, "x").unwrap();
    assert!(claim_cli_ownership(&w.guard, &w.roots, &exe, 5).unwrap());
    assert!(claim_cli_ownership(&w.guard, &w.roots, &exe, 6).unwrap());
    write_owner(&w.guard, &w.roots, Owner::Desktop, "/a/pacer", 7).unwrap();
    assert!(!claim_cli_ownership(&w.guard, &w.roots, &exe, 8).unwrap());
    assert_eq!(read_owner(&w.roots).unwrap().owner, Owner::Desktop);
}

#[test]
fn the_cli_never_claims_an_executable_inside_an_app_bundle() {
    let w = world();
    w.app();
    assert!(!claim_cli_ownership(&w.guard, &w.roots, &w.roots.app_cli(), 1).unwrap());
    assert!(!w.roots.owner_file().exists());
}

#[test]
fn a_desktop_owner_makes_other_clis_defer_but_not_its_own_bundled_cli() {
    let w = world();
    w.app();
    write_owner(
        &w.guard,
        &w.roots,
        Owner::Desktop,
        &w.roots.app_cli().to_string_lossy(),
        1,
    )
    .unwrap();
    let other = w.roots.bin_dir.join("pacer");
    let refusal = owner_refusal(&w.roots, "update", &w.env, &other).unwrap();
    assert!(
        refusal.starts_with("pacer update: pacer is managed by the pacer app"),
        "{refusal}"
    );
    // The bundled CLI itself, and a binary running from the bundle's directory, proceed.
    assert!(owner_refusal(&w.roots, "update", &w.env, &w.roots.app_cli()).is_none());
    let mut env = w.env.clone();
    env.insert("PACER_BIN".into(), w.roots.app_cli().display().to_string());
    assert!(owner_refusal(&w.roots, "update", &env, &other).is_none());
    write_owner(&w.guard, &w.roots, Owner::Cli, "/a/pacer", 2).unwrap();
    assert!(owner_refusal(&w.roots, "update", &w.env, &other).is_none());
}

#[test]
fn a_consented_desktop_without_a_record_gets_one_once() {
    let w = world();
    w.app();
    let dir = desktop_config_dir(&w.roots, &w.env, "dev.pacer.desktop.fixture");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("consent.json"),
        r#"{"at":"2026-01-01T00:00:00Z","path":true,"keep":false}"#,
    )
    .unwrap();
    assert!(
        migrate_consented_desktop(&w.guard, &w.roots, &w.env, "dev.pacer.desktop.fixture", 9)
            .unwrap()
    );
    let record = read_owner(&w.roots).unwrap();
    assert_eq!(record.owner, Owner::Desktop);
    assert_eq!(record.executable, w.roots.app_cli().to_string_lossy());
    // Once: a second call, or an existing record, changes nothing.
    write_owner(&w.guard, &w.roots, Owner::Cli, "/a/pacer", 10).unwrap();
    assert!(
        !migrate_consented_desktop(&w.guard, &w.roots, &w.env, "dev.pacer.desktop.fixture", 11)
            .unwrap()
    );
    assert_eq!(read_owner(&w.roots).unwrap().owner, Owner::Cli);
}

#[test]
fn keep_mine_or_a_missing_bundle_or_no_consent_writes_nothing() {
    let w = world();
    let id = "dev.pacer.desktop.fixture";
    assert!(!migrate_consented_desktop(&w.guard, &w.roots, &w.env, id, 1).unwrap());
    let dir = desktop_config_dir(&w.roots, &w.env, id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("consent.json"),
        r#"{"at":"x","path":false,"keep":false}"#,
    )
    .unwrap();
    // No bundled CLI: nothing to own.
    assert!(!migrate_consented_desktop(&w.guard, &w.roots, &w.env, id, 1).unwrap());
    w.app();
    fs::write(
        dir.join("consent.json"),
        r#"{"at":"x","path":false,"keep":true}"#,
    )
    .unwrap();
    assert!(!migrate_consented_desktop(&w.guard, &w.roots, &w.env, id, 1).unwrap());
    assert!(!w.roots.owner_file().exists());
}
