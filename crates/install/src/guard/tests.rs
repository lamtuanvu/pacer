#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::symlink;

/// A fake "account" with its own real-install layout, and an unrelated work directory.
struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
    guard: Guard,
    real: RealInstall,
}

fn fixture(create: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("account");
    let work = dir.path().join("work");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&home).unwrap();
    let real = RealInstall::at(&home);
    if create {
        for file in [
            &real.cli,
            &real.core,
            &real.service_plist,
            &real.systemd_unit,
        ] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        fs::create_dir_all(&real.pacer_home).unwrap();
    }
    Fixture {
        guard: Guard::new(real.clone(), false),
        _dir: dir,
        home,
        work,
        real,
    }
}

fn refused(f: &Fixture, path: &Path) -> String {
    f.guard
        .check_path(path, "write the test file")
        .unwrap_err()
        .to_string()
}

fn allowed(f: &Fixture, path: &Path) {
    f.guard.check_path(path, "write").unwrap();
}

#[test]
fn each_protected_path_is_refused_and_the_message_names_the_rule() {
    for create in [true, false] {
        let f = fixture(create);
        for path in f.real.paths() {
            let message = refused(&f, path);
            assert!(message.contains("rule: never touch the user's real pacer install"));
            assert!(message.contains("ADR 0021"));
            assert!(message.contains(&path.display().to_string()));
            assert!(message.contains("PACER_ALLOW_REAL_INSTALL=1"));
        }
        refused(&f, &f.real.pacer_home.join("state/tasks.db"));
        refused(&f, &f.real.app.join("Contents/Resources/pacer"));
    }
}

#[test]
fn the_default_install_paths_are_the_documented_ones() {
    let real = RealInstall::at(Path::new("/home/u"));
    assert_eq!(real.app, Path::new("/Applications/pacer.app"));
    assert_eq!(real.cli, Path::new("/home/u/.local/bin/pacer"));
    assert_eq!(real.core, Path::new("/home/u/.local/bin/pacer-core"));
    assert_eq!(real.pacer_home, Path::new("/home/u/.pacer"));
    assert_eq!(
        real.service_plist,
        Path::new("/home/u/Library/LaunchAgents/com.pacer.serve.plist")
    );
}

#[test]
fn a_symlink_to_a_protected_path_is_refused_whether_or_not_it_exists() {
    for create in [true, false] {
        let f = fixture(create);
        for (index, target) in f.real.paths().into_iter().enumerate() {
            let link = f.work.join(format!("link{index}"));
            symlink(target, &link).unwrap();
            refused(&f, &link);
            refused(&f, &link.join("child"));
        }
    }
}

#[test]
fn a_chain_of_links_and_a_relative_link_resolve_to_the_protected_path() {
    let f = fixture(false);
    symlink(&f.real.cli, f.work.join("b")).unwrap();
    symlink(f.work.join("b"), f.work.join("a")).unwrap();
    refused(&f, &f.work.join("a"));
    let relative = f.work.join("c");
    symlink("../account/.local/bin/pacer", &relative).unwrap();
    refused(&f, &relative);
}

#[test]
fn a_symlinked_parent_directory_reaches_the_protected_child() {
    let f = fixture(false);
    symlink(f.home.join(".local/bin"), f.work.join("bin")).unwrap();
    refused(&f, &f.work.join("bin/pacer"));
    refused(&f, &f.work.join("bin/pacer-core"));
    allowed(&f, &f.work.join("bin/other-tool"));
}

#[test]
fn dot_dot_is_applied_after_the_symlinks_before_it() {
    let f = fixture(true);
    // work/hop -> account/.local/bin ; work/hop/.. is account/.local, not work.
    symlink(f.home.join(".local/bin"), f.work.join("hop")).unwrap();
    refused(&f, &f.work.join("hop/../bin/pacer"));
    // A lexical collapse would call this work/.pacer; the filesystem says account/.pacer.
    symlink(&f.home, f.work.join("homelink")).unwrap();
    refused(&f, &f.work.join("homelink/sub/../.pacer"));
    // Plain dot-dot on real directories.
    refused(&f, &f.home.join(".local/bin/../bin/pacer"));
    refused(&f, &f.work.join("../account/.pacer/x"));
    // Dot-dot through components that do not exist still ends at the protected path.
    refused(&f, &f.home.join("missing/../.pacer"));
}

#[test]
fn a_relative_path_resolves_against_the_working_directory() {
    let f = fixture(false);
    let relative = pathdiff(&f.real.cli);
    refused(&f, &relative);
}

fn pathdiff(target: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let mut up = PathBuf::new();
    for _ in cwd.components().skip(1) {
        up.push("..");
    }
    up.join(target.strip_prefix("/").unwrap())
}

#[cfg(target_os = "macos")]
#[test]
fn a_different_case_is_refused_on_a_case_insensitive_filesystem() {
    let f = fixture(false);
    refused(&f, Path::new("/Applications/Pacer.app"));
    refused(&f, Path::new("/APPLICATIONS/PACER.APP/Contents"));
    let upper = PathBuf::from(f.real.cli.to_string_lossy().to_uppercase());
    refused(&f, &upper);
    refused(&f, &f.home.join(".PACER"));
}

#[test]
fn a_link_loop_is_refused() {
    let f = fixture(false);
    symlink(f.work.join("two"), f.work.join("one")).unwrap();
    symlink(f.work.join("one"), f.work.join("two")).unwrap();
    refused(&f, &f.work.join("one"));
}

#[test]
fn unrelated_and_sibling_paths_are_allowed() {
    let f = fixture(true);
    allowed(&f, &f.work.join("anything"));
    allowed(&f, &f.work.join("missing/deeper/file"));
    allowed(&f, &f.home.join(".pacer-other"));
    allowed(&f, &f.home.join(".local/bin/pacer.bak"));
    allowed(&f, &f.home.join(".local/bin/pacer-core2"));
    allowed(&f, Path::new("/Applications/other.app"));
    allowed(&f, &f.home.join(".local/bin/pacer-other"));
    symlink(f.work.join("anything"), f.work.join("harmless")).unwrap();
    allowed(&f, &f.work.join("harmless"));
}

#[test]
fn a_tree_check_also_refuses_a_directory_that_contains_the_install() {
    let f = fixture(true);
    for ancestor in [
        f.home.clone(),
        f.home.join(".local"),
        f.home.join(".local/bin"),
        f.home.join("Library"),
    ] {
        allowed(&f, &ancestor);
        assert!(f.guard.check_tree(&ancestor, "remove").is_err());
    }
    f.guard.check_tree(&f.work, "remove").unwrap();
    f.guard
        .check_tree(&f.home.join(".config/other"), "remove")
        .unwrap();
}

#[test]
fn the_real_service_label_and_unit_are_refused_and_test_labels_are_not() {
    let f = fixture(false);
    assert!(f.guard.check_label("com.pacer.serve", "bootstrap").is_err());
    assert!(
        f.guard
            .check_label("pacer-serve.service", "enable")
            .is_err()
    );
    f.guard
        .check_label("com.pacer.test.abc123", "bootstrap")
        .unwrap();
    f.guard
        .check_label("com.pacer.serve.other", "bootstrap")
        .unwrap();
}

#[test]
fn the_allow_switch_and_the_user_verb_unguarded_guard_permit_the_real_install() {
    let f = fixture(false);
    let allow = Guard::new(f.real.clone(), true);
    allow.check_path(&f.real.cli, "write").unwrap();
    allow.check_label("com.pacer.serve", "bootstrap").unwrap();
    Guard::user_verb_unguarded()
        .check_path(&f.real.cli, "write")
        .unwrap();
    assert!(f.guard.check_path(&f.real.cli, "write").is_err());
}

#[test]
fn from_env_reads_only_the_exact_allow_value_and_the_account_home() {
    let env = |value: Option<&str>| {
        value
            .map(|v| HashMap::from([(ALLOW_ENV.to_owned(), v.to_owned())]))
            .unwrap_or_default()
    };
    let account = RealInstall::of_account().unwrap();
    for value in [None, Some("0"), Some("true"), Some("")] {
        let guard = Guard::from_env(&env(value)).unwrap();
        assert!(guard.check_path(&account.cli, "write").is_err());
        assert!(guard.check_path(&account.pacer_home, "write").is_err());
    }
    Guard::from_env(&env(Some("1")))
        .unwrap()
        .check_path(&account.cli, "write")
        .unwrap();
    // A temp HOME in the environment does not move the protected set.
    let mut fake = env(None);
    fake.insert("HOME".into(), "/tmp/not-the-account".into());
    assert!(
        Guard::from_env(&fake)
            .unwrap()
            .check_path(&account.cli, "write")
            .is_err()
    );
}

// ---- review round 1 regressions ----

#[cfg(target_os = "macos")]
#[test]
fn the_data_volume_firmlink_reaches_the_protected_paths_and_is_refused() {
    let f = fixture(true);
    let canon = fs::canonicalize(&f.real.pacer_home).unwrap();
    let firm = PathBuf::from(format!("/System/Volumes/Data{}", canon.display()));
    assert!(firm.exists(), "the firmlink reaches the fixture");
    refused(&f, &firm.join("state.db"));
    refused(&f, &firm);
    refused(
        &f,
        Path::new("/System/Volumes/Data/Applications/pacer.app/Contents/Resources/pacer"),
    );
    allowed(
        &f,
        &PathBuf::from(format!(
            "/System/Volumes/Data{}",
            f.work.canonicalize().unwrap().display()
        ))
        .join("x"),
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_unicode_normalization_difference_in_the_home_is_refused_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let nfc = dir.path().join("jos\u{e9}");
    let nfd = dir.path().join("jose\u{301}");
    fs::create_dir_all(nfc.join(".pacer")).unwrap();
    let guard = Guard::new(RealInstall::at(&nfc), false);
    assert!(nfd.exists(), "the filesystem folds the two spellings");
    assert!(guard.check_path(&nfd.join(".pacer/x"), "w").is_err());
    let guard = Guard::new(RealInstall::at(&nfd), false);
    assert!(guard.check_path(&nfc.join(".pacer/x"), "w").is_err());
}

#[test]
fn a_hard_link_to_a_protected_file_is_refused() {
    let f = fixture(true);
    let link = f.work.join("core-hardlink");
    fs::hard_link(&f.real.core, &link).unwrap();
    refused(&f, &link);
    let other = f.work.join("unrelated");
    fs::write(&other, "x").unwrap();
    allowed(&f, &other);
}

#[test]
fn a_protected_path_that_cannot_be_resolved_refuses_everything() {
    let f = fixture(false);
    symlink(&f.real.pacer_home, &f.real.pacer_home).unwrap(); // a loop
    refused(&f, &f.work.join("anything"));
}

#[test]
fn labels_are_compared_trimmed_case_folded_and_without_a_domain_prefix() {
    let f = fixture(false);
    for label in [
        "com.pacer.serve",
        "gui/501/com.pacer.serve",
        "user/501/com.pacer.serve",
        "com.pacer.serve ",
        " com.pacer.serve\n",
        "COM.PACER.SERVE",
        "pacer-serve",
        "Pacer-Serve.service",
        "a b",
        "x/y",
    ] {
        assert!(f.guard.check_label(label, "x").is_err(), "{label:?}");
    }
    f.guard.check_label("com.pacer.test.n1", "x").unwrap();
}
