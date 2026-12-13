#![allow(clippy::unwrap_used)]
use crate::replace::*;
use pacer_foundation::Ctx;
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn protected_paths_and_links_are_refused_without_writes() {
    let real = pacer_install::guard::RealInstall::of_account().unwrap();
    for p in [
        &real.cli,
        &real.core,
        &real.pacer_home,
        &real.service_plist,
        &real.app.join("Contents/Resources/pacer"),
    ] {
        assert!(guard_target(p).is_err(), "{}", p.display());
    }
    let tmp = tempfile::tempdir().unwrap();
    let link = tmp.path().join("pacer");
    symlink(&real.cli, &link).unwrap();
    assert!(guard_target(&link).is_err());
}

#[test]
fn staged_smoke_and_atomic_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("pacer");
    fs::write(&path, "old binary").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("data"),
        HashMap::new(),
        123.0,
    );
    for body in [
        b"#!/bin/sh\nexit 1\n".as_slice(),
        b"#!/bin/sh\necho pacer 9.9.9\n",
    ] {
        assert!(replace(&ctx, &path, body, "1.2.3").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old binary");
        assert!(!tmp.path().join("pacer.bak").exists());
    }
    let body = b"#!/bin/sh\necho pacer 1.2.3\n";
    let (real, backup) = replace(&ctx, &path, body, "1.2.3").unwrap();
    assert_eq!(fs::read(real).unwrap(), body);
    assert_eq!(fs::read_to_string(backup).unwrap(), "old binary");
}

#[test]
fn existing_stage_is_not_truncated_and_backup_symlink_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("pacer");
    fs::write(&target, "old").unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("data"),
        HashMap::new(),
        123.0,
    );
    let stage = tmp
        .path()
        .join(format!(".pacer.update-{}", std::process::id()));
    fs::write(&stage, "do not truncate").unwrap();
    assert!(replace(&ctx, &target, b"new", "1.0.0").is_err());
    assert_eq!(fs::read_to_string(stage).unwrap(), "do not truncate");
}
