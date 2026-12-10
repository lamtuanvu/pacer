//! Pure checks: nothing here calls a manager. Every case that must not reach the real job
//! asserts the decision, the guard and the manager's `kind()` only.
#![allow(clippy::unwrap_used)]
use super::*;
use crate::testkit::world;

/// A temp fixture bundle with a CLI inside, the layout AGENTS.md prescribes for tests.
fn fixture_app(dir: &Path) -> PathBuf {
    let exe = dir.join("fixture.app/Contents/Resources/pacer");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "x").unwrap();
    exe
}

fn env_with(pairs: &[(&str, String)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn assert_protected(env: &HashMap<String, String>, exe: &Path, label: &str) {
    let roots = InstallRoots::resolve(env).unwrap();
    let home = account_home().unwrap();
    assert_eq!(
        decide(env, exe, &roots, &home),
        Decision {
            unguarded: false,
            real_manager: false
        },
        "{label}"
    );
    let guard = guard_for(env, exe, &roots).unwrap();
    assert!(
        guard
            .check_path(&home.join(".local/bin/pacer"), "x")
            .is_err(),
        "{label}: the guard still protects the real command"
    );
    assert!(
        guard.check_label("com.pacer.serve", "x").is_err(),
        "{label}"
    );
    assert_eq!(
        manager_for(env, &guard, &roots, exe).kind(),
        "refused",
        "{label}"
    );
}

#[test]
fn a_fixture_bundle_under_the_real_home_keeps_the_guard_and_gets_no_manager() {
    let w = world();
    let exe = fixture_app(w.dir.path());
    let home = account_home().unwrap().display().to_string();
    assert_protected(
        &env_with(&[("HOME", home)]),
        &exe,
        "real HOME, default PACER_HOME",
    );
}

#[test]
fn a_fixture_bundle_under_the_real_home_with_a_temp_pacer_home_keeps_the_guard() {
    let w = world();
    let exe = fixture_app(w.dir.path());
    let home = account_home().unwrap().display().to_string();
    let pacer_home = w.dir.path().join("ph").display().to_string();
    assert_protected(
        &env_with(&[("HOME", home), ("PACER_HOME", pacer_home)]),
        &exe,
        "real HOME, temp PACER_HOME",
    );
}

#[test]
fn a_fixture_bundle_with_a_temp_home_keeps_the_guard_even_with_the_allow_switch() {
    let w = world();
    let exe = fixture_app(w.dir.path());
    let mut env = w.env.clone();
    assert_protected(&env, &exe, "temp HOME");
    env.insert(ALLOW_ENV.into(), "1".into());
    let roots = InstallRoots::resolve(&env).unwrap();
    let home = account_home().unwrap();
    // The switch lifts the guard for the maintainer's own roots only; temp roots get no manager.
    assert!(!decide(&env, &exe, &roots, &home).real_manager);
    assert_eq!(
        manager_for(&env, &Guard::from_env(&env).unwrap(), &roots, &exe).kind(),
        "refused"
    );
}

#[test]
fn the_installed_binary_on_its_own_roots_is_decided_by_identity() {
    // A fake account, so no real path is read or touched.
    let w = world();
    let account = w.dir.path().join("account");
    let cli = account.join(".local/bin/pacer");
    fs::create_dir_all(cli.parent().unwrap()).unwrap();
    fs::write(&cli, "x").unwrap();
    let env = env_with(&[("HOME", account.display().to_string())]);
    let mut other_app = env.clone();
    other_app.insert(
        "PACER_APP_PATH".into(),
        w.dir.path().join("fixture.app").display().to_string(),
    );
    let moved = InstallRoots::resolve(&other_app).unwrap();
    assert!(
        !decide(&other_app, &cli, &moved, &account).unguarded,
        "a fixture app path is not the account's app"
    );
    let roots = InstallRoots::resolve(&env).unwrap();
    assert_eq!(roots.app, PathBuf::from(DEFAULT_APP));
    assert_eq!(
        decide(&env, &cli, &roots, &account),
        Decision {
            unguarded: true,
            real_manager: true
        }
    );
    // A copy next to it under another name is not the installed binary.
    let copy = account.join(".local/bin/pacer-dev-copy");
    fs::write(&copy, "x").unwrap();
    assert_eq!(
        decide(&env, &copy, &roots, &account),
        Decision {
            unguarded: false,
            real_manager: false
        }
    );
    // Own roots with the maintainer's switch: the real manager, the guard off only if installed.
    let mut allowed = env.clone();
    allowed.insert(ALLOW_ENV.into(), "1".into());
    assert_eq!(
        decide(&allowed, &copy, &roots, &account),
        Decision {
            unguarded: false,
            real_manager: true
        }
    );
}

#[test]
fn a_dev_binary_outside_a_target_dir_with_a_temp_home_gets_a_refusing_manager() {
    let w = world();
    let exe = w.dir.path().join("cache/pacer-cargo-target/debug/pacer");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "x").unwrap();
    let roots = &w.roots;
    let manager = manager_for(&w.env, &w.guard, roots, &exe);
    assert_eq!(manager.kind(), "refused");
    assert!(manager.bootstrap("com.pacer.test.x", &roots.cli).is_err());
    assert!(manager.bootout("com.pacer.test.x").is_err());
    assert!(manager.restart("com.pacer.test.x").is_err());
    assert!(manager.state("com.pacer.test.x").is_err());
}

/// A development build symlinked or copied to the command link has the link's identity but is
/// still a development build: it never gets the unguarded verbs or the real manager.
#[test]
fn a_development_build_behind_the_command_link_is_not_the_installed_pacer() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap().join("acct");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let env = env_with(&[("HOME", home.display().to_string())]);
    let roots = InstallRoots::resolve(&env).unwrap();
    // A release-style binary at the link is the installed pacer.
    fs::write(bin.join("pacer"), "x").unwrap();
    assert_eq!(
        decide(&env, &bin.join("pacer"), &roots, &home),
        Decision {
            unguarded: true,
            real_manager: true
        }
    );
    // The same link pointing at a cargo target directory is not.
    let dev = home.join("build/target/debug");
    fs::create_dir_all(&dev).unwrap();
    fs::write(dev.join("pacer"), "x").unwrap();
    fs::remove_file(bin.join("pacer")).unwrap();
    std::os::unix::fs::symlink(dev.join("pacer"), bin.join("pacer")).unwrap();
    assert_eq!(
        decide(&env, &bin.join("pacer"), &roots, &home),
        Decision {
            unguarded: false,
            real_manager: false
        }
    );
    let with_switch = env_with(&[
        ("HOME", home.display().to_string()),
        ("PACER_ALLOW_REAL_INSTALL", "1".into()),
    ]);
    assert!(!installed_identity(&bin.join("pacer"), &home));
    assert!(decide(&with_switch, &bin.join("pacer"), &roots, &home).real_manager);
}

/// The agent-connect engine writes the data home only as the installed pacer on its own roots;
/// a development build, or any other root, keeps the real-install guard (S4.5).
#[test]
fn the_engine_guard_is_off_only_for_the_installed_pacer_on_its_own_roots() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap().join("acct");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("pacer"), "x").unwrap();
    let env = env_with(&[("HOME", home.display().to_string())]);
    let roots = InstallRoots::resolve(&env).unwrap();
    let real = RealInstall::at(&home);
    let guarded = || Guard::new(RealInstall::at(&home), false);
    let installed = decide(&env, &bin.join("pacer"), &roots, &home);
    assert!(
        choose(installed, guarded())
            .check_path(&real.pacer_home.join("install-manifest.json"), "write")
            .is_ok()
    );
    // The same roots with a binary that is not the installed one stay protected.
    let dev = home.join("build/target/debug/pacer");
    fs::create_dir_all(dev.parent().unwrap()).unwrap();
    fs::write(&dev, "x").unwrap();
    let not_installed = decide(&env, &dev, &roots, &home);
    assert!(
        choose(not_installed, guarded())
            .check_path(&real.pacer_home.join("install-manifest.json"), "write")
            .is_err()
    );
    // The installed binary on somebody else's data home stays protected too.
    let other = env_with(&[
        ("HOME", home.display().to_string()),
        (
            "PACER_HOME",
            dir.path().join("elsewhere").display().to_string(),
        ),
    ]);
    let other_roots = InstallRoots::resolve(&other).unwrap();
    let foreign = decide(&other, &bin.join("pacer"), &other_roots, &home);
    assert!(!foreign.unguarded);
}
