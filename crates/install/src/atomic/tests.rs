#![allow(clippy::unwrap_used)]
use super::*;
use crate::guard::RealInstall;
use std::os::unix::fs::symlink;

fn open() -> Guard {
    Guard::user_verb_unguarded()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect()
}

#[test]
fn a_write_replaces_the_file_and_sets_the_exact_mode_whatever_the_umask() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.json");
    for exact in [0o600, 0o644, 0o666, 0o755, 0o640] {
        write_atomic(&open(), &file, exact.to_string().as_bytes(), exact).unwrap();
        assert_eq!(mode(&file), exact);
        assert_eq!(fs::read_to_string(&file).unwrap(), exact.to_string());
    }
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_replace_changes_the_mode_of_an_existing_file_to_the_requested_one() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a");
    fs::write(&file, "old").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    write_atomic(&open(), &file, b"new", 0o600).unwrap();
    assert_eq!(mode(&file), 0o600);
}

#[test]
fn a_failed_rename_leaves_the_target_and_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("t");
    fs::create_dir_all(target.join("child")).unwrap();
    assert!(write_atomic(&open(), &target, b"x", 0o600).is_err());
    assert!(target.join("child").is_dir());
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_failed_fill_leaves_the_old_file_and_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("keep");
    fs::write(&file, "old").unwrap();
    assert!(copy_atomic(&open(), &dir.path().join("missing"), &file, 0o600).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "old");
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_symlink_target_is_replaced_and_its_destination_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("dest");
    fs::write(&destination, "precious").unwrap();
    let link = dir.path().join("link");
    symlink(&destination, &link).unwrap();
    write_atomic(&open(), &link, b"new", 0o600).unwrap();
    assert_eq!(fs::read_to_string(&destination).unwrap(), "precious");
    assert!(
        !fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(&link).unwrap(), "new");
}

#[test]
fn copy_replaces_atomically_and_sets_the_mode() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    fs::write(&source, "binary").unwrap();
    let target = dir.path().join("dst");
    copy_atomic(&open(), &source, &target, 0o755).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "binary");
    assert_eq!(mode(&target), 0o755);
}

#[test]
fn a_backup_keeps_the_old_inode_across_the_rename_and_replaces_an_older_backup() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("pacer");
    let backup = dir.path().join("pacer.bak");
    fs::write(&backup, "ancient").unwrap();
    write_atomic(&open(), &target, b"v1", 0o755).unwrap();
    link_or_copy(&open(), &target, &backup).unwrap();
    write_atomic(&open(), &target, b"v2", 0o755).unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), "v1");
    assert_eq!(fs::read_to_string(&target).unwrap(), "v2");
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_symlink_is_repointed_in_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("pacer");
    fs::write(dir.path().join("a"), "a").unwrap();
    fs::write(dir.path().join("b"), "b").unwrap();
    symlink_atomic(&open(), &dir.path().join("a"), &link).unwrap();
    symlink_atomic(&open(), &dir.path().join("b"), &link).unwrap();
    assert_eq!(fs::read_to_string(&link).unwrap(), "b");
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn ensure_dir_creates_every_missing_level_with_the_exact_mode() {
    let dir = tempfile::tempdir().unwrap();
    let deep = dir.path().join("a/b/c");
    ensure_dir(&open(), &deep, 0o700).unwrap();
    for path in [dir.path().join("a"), dir.path().join("a/b"), deep.clone()] {
        assert_eq!(mode(&path), 0o700);
    }
    ensure_dir(&open(), &deep, 0o755).unwrap();
    assert_eq!(mode(&deep), 0o700, "an existing directory keeps its mode");
}

#[test]
fn remove_file_removes_a_link_not_its_destination_and_ignores_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("dest");
    fs::write(&destination, "x").unwrap();
    let link = dir.path().join("link");
    symlink(&destination, &link).unwrap();
    remove_file(&open(), &link).unwrap();
    assert!(destination.exists());
    remove_file(&open(), &link).unwrap();
}

#[test]
fn a_refused_call_writes_nothing_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("account");
    fs::create_dir_all(&home).unwrap();
    let real = RealInstall::at(&home);
    let guard = Guard::new(real.clone(), false);
    let outside = dir.path().join("work");
    fs::create_dir_all(&outside).unwrap();
    let link = outside.join("cli");
    symlink(&real.cli, &link).unwrap(); // dangling: the real file does not exist

    for path in [&real.cli, &real.core, &link, &real.pacer_home.join("x")] {
        assert!(write_atomic(&guard, path, b"x", 0o600).is_err());
        assert!(copy_atomic(&guard, &outside, path, 0o600).is_err());
        assert!(link_or_copy(&guard, &outside, path).is_err());
        assert!(symlink_atomic(&guard, &outside, path).is_err());
        assert!(ensure_dir(&guard, path, 0o700).is_err());
        assert!(remove_file(&guard, path).is_err());
    }
    let error = write_atomic(&guard, &real.cli, b"x", 0o600).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("ADR 0021"));
    assert!(
        !home.join(".local").exists(),
        "no parent directory was created"
    );
    assert!(!home.join(".pacer").exists());
    assert!(leftovers(&outside).is_empty());
}

// ---- review round 1 regressions ----

#[test]
fn ensure_dir_rejects_dot_dot_and_never_creates_a_protected_directory_through_it() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("account");
    fs::create_dir_all(&home).unwrap();
    let guard = Guard::new(RealInstall::at(&home), false);
    for path in [
        home.join(".pacer/../work"),
        home.join(".local/bin/pacer/../x"),
    ] {
        let error = ensure_dir(&guard, &path, 0o700).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    assert!(!home.join(".pacer").exists());
    assert!(!home.join(".local").exists());
    assert!(!home.join("work").exists());
}

#[test]
fn remove_file_with_a_missing_parent_is_not_an_error() {
    remove_file(
        &open(),
        &tempfile::tempdir().unwrap().path().join("nope/dir/file"),
    )
    .unwrap();
}

#[test]
fn a_very_long_target_name_still_writes() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("a".repeat(250));
    write_atomic(&open(), &long, b"x", 0o600).unwrap();
    copy_atomic(&open(), &long, &dir.path().join("b".repeat(250)), 0o600).unwrap();
    assert!(leftovers(dir.path()).is_empty());
    let unicode = dir.path().join("é".repeat(120));
    write_atomic(&open(), &unicode, b"x", 0o600).unwrap();
}

#[test]
fn a_backup_of_a_protected_file_is_refused_so_no_second_name_for_the_real_inode_appears() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("account");
    let real = RealInstall::at(&home);
    fs::create_dir_all(real.cli.parent().unwrap()).unwrap();
    fs::write(&real.cli, "real").unwrap();
    let guard = Guard::new(real.clone(), false);
    let backup = dir.path().join("backup");
    assert!(link_or_copy(&guard, &real.cli, &backup).is_err());
    assert!(!backup.exists());
}
