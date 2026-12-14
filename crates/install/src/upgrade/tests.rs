#![allow(clippy::unwrap_used)]
use super::*;
use crate::testkit::world;

#[test]
fn companion_cleanup_is_idempotent_and_never_follows_links() {
    let w = world();
    let core = w.roots.bin_dir.join("pacer-core");
    fs::write(&core, "never execute this").unwrap();
    remove_core(&w.guard, &core).unwrap();
    assert!(!core.exists());
    remove_core(&w.guard, &core).unwrap();
    let other = w.dir.path().join("keep");
    fs::write(&other, "keep").unwrap();
    std::os::unix::fs::symlink(&other, &core).unwrap();
    remove_core(&w.guard, &core).unwrap();
    assert!(core.is_symlink());
    assert_eq!(fs::read_to_string(other).unwrap(), "keep");
}

#[test]
fn protected_companion_is_refused_before_reading_or_removing_it() {
    let w = world();
    let protected = w.dir.path().join("account/.local/bin/pacer-core");
    assert!(matches!(
        remove_core(&w.guard, &protected),
        Err(Failure::NotAllowed(_))
    ));
}
