use super::*;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

fn private_tree(home: &Path) -> PathBuf {
    let dir = home.join("desktop-updates/native/inst/tx-1");
    let ok = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir);
    assert!(ok.is_ok());
    for part in [
        "desktop-updates",
        "desktop-updates/native",
        "desktop-updates/native/inst",
    ] {
        let _ = std::fs::set_permissions(home.join(part), std::fs::Permissions::from_mode(0o700));
    }
    dir
}

fn write(path: &Path, bytes: &[u8], mode: u32) {
    assert!(std::fs::write(path, bytes).is_ok());
    assert!(std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).is_ok());
}

#[test]
fn a_private_record_is_read_with_its_digest() {
    let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let dir = private_tree(temp.path());
    assert_eq!(
        transaction_dir(temp.path(), "inst", "tx-1").ok(),
        dir.canonicalize().ok()
    );
    write(&dir.join("prepared.json"), b"{}", 0o600);
    let (bytes, digest) = read_record(&dir, "prepared.json").unwrap_or_default();
    assert_eq!(bytes, b"{}");
    assert_eq!(
        digest,
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
}

#[test]
fn shared_linked_oversized_or_traversing_records_are_refused() {
    let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let dir = private_tree(temp.path());
    assert_eq!(transaction_dir(temp.path(), "inst", "../tx-1"), Err(Denied));
    assert_eq!(transaction_dir(temp.path(), "inst", "missing"), Err(Denied));
    write(&dir.join("shared.json"), b"{}", 0o644);
    assert_eq!(read_record(&dir, "shared.json"), Err(Denied));
    write(&dir.join("big.json"), &vec![b' '; 262_145], 0o600);
    assert_eq!(read_record(&dir, "big.json"), Err(Denied));
    write(&dir.join("real.json"), b"{}", 0o600);
    assert!(std::fs::hard_link(dir.join("real.json"), dir.join("hard.json")).is_ok());
    assert_eq!(read_record(&dir, "hard.json"), Err(Denied));
    assert!(std::os::unix::fs::symlink(dir.join("real.json"), dir.join("soft.json")).is_ok());
    assert_eq!(read_record(&dir, "soft.json"), Err(Denied));
    assert_eq!(read_record(&dir, "../x.json"), Err(Denied));
    let _ = std::fs::set_permissions(
        temp.path().join("desktop-updates/native/inst"),
        std::fs::Permissions::from_mode(0o755),
    );
    assert_eq!(transaction_dir(temp.path(), "inst", "tx-1"), Err(Denied));
}

#[test]
fn a_recovery_helper_must_be_private_executable_and_match_its_hash() {
    let temp = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let dir = private_tree(temp.path());
    let path = dir.join("pacer-update-helper");
    write(&path, b"helper", 0o700);
    let sha = format!("{:x}", Sha256::digest(b"helper"));
    assert_eq!(recovery_helper(&dir, &sha).ok(), Some(path.clone()));
    assert_eq!(recovery_helper(&dir, &"0".repeat(64)), Err(Denied));
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    assert_eq!(recovery_helper(&dir, &sha), Err(Denied));
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    assert_eq!(recovery_helper(&dir, &sha), Err(Denied));
}
