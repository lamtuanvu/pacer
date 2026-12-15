use super::*;
use std::collections::HashMap;

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |k| map.get(k).cloned()
}

#[test]
fn socket_lives_under_a_private_pacer_uid_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().to_str().unwrap();
    let path = socket_path_in(Path::new("/some/run/dir"), &env_of(&[("TMPDIR", base)])).unwrap();
    assert!(path.starts_with(tmp.path().join(format!("pacer-{}", uid()))));
    let meta = std::fs::metadata(path.parent().unwrap()).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o700);
    assert!(path.to_str().unwrap().len() <= MAX_SOCKET_PATH);
}

#[test]
fn a_symlinked_runtime_dir_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = tmp.path().join(format!("pacer-{}", uid()));
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(ensure_private_dir(&link).is_err());
}

#[test]
fn a_group_accessible_dir_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shared");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ensure_private_dir(&dir).is_err());
}

#[test]
fn an_over_long_candidate_falls_through_to_the_next() {
    let tmp = tempfile::tempdir().unwrap();
    let long = tmp.path().join("x".repeat(90));
    std::fs::create_dir(&long).unwrap();
    let short = tempfile::tempdir().unwrap();
    let ok = socket_path_in(
        Path::new("/r"),
        &env_of(&[
            ("TMPDIR", long.to_str().unwrap()),
            ("XDG_RUNTIME_DIR", short.path().to_str().unwrap()),
        ]),
    )
    .unwrap();
    assert!(ok.starts_with(short.path()), "{ok:?}");
}

#[test]
fn a_world_writable_base_without_the_sticky_bit_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("open");
    std::fs::create_dir(&base).unwrap();
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(check_base(&base).is_err());
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o1777)).unwrap();
    assert!(check_base(&base).is_ok());
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(check_base(&base).is_ok());
}

#[test]
fn the_fallback_directory_is_fresh_private_and_unpredictable() {
    let a = fallback_dir("x.sock").unwrap();
    let b = fallback_dir("x.sock").unwrap();
    assert_ne!(a, b);
    for path in [&a, &b] {
        let dir = path.parent().unwrap();
        assert_eq!(std::fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
        assert!(path.as_os_str().len() <= MAX_SOCKET_PATH);
        remove_fallback_dir(path);
        assert!(!dir.exists(), "the one-off directory is removed");
    }
    // The shared per-user directory is never removed.
    let shared = tempfile::tempdir().unwrap();
    let sock = shared
        .path()
        .join(format!("pacer-{}", uid()))
        .join("x.sock");
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    remove_fallback_dir(&sock);
    assert!(sock.parent().unwrap().exists());
}

#[test]
fn sweep_removes_only_dead_strict_names_that_are_old_enough() {
    let base = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let shared = runtime.path().join(format!("pacer-{}", uid()));
    ensure_private_dir_all(&shared);
    let live_dir = Path::new("/runs/live/1");
    let dead = shared.join(format!("{}.sock", "0123456789abcdef"));
    let live = shared.join(socket_name(live_dir));
    let odd = shared.join("notes.sock");
    for p in [&dead, &live] {
        std::fs::write(p, "").unwrap();
    }
    std::fs::write(&odd, "").unwrap();
    let one_off = base
        .path()
        .join(format!("pacer-{}-{}", uid(), "a".repeat(32)));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&one_off)
        .unwrap();
    std::fs::write(one_off.join("fedcba9876543210.sock"), "").unwrap();
    let stranger = base
        .path()
        .join(format!("pacer-{}-{}", uid(), "b".repeat(32)));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&stranger)
        .unwrap();
    std::fs::write(stranger.join("keep.txt"), "x").unwrap();
    let shared_text = shared.to_str().unwrap().to_owned();
    let env = |k: &str| (k == "PACER_RUNTIME_DIR").then(|| shared_text.clone());
    // Too young: nothing goes.
    let young = sweep_leaked(
        &env,
        base.path(),
        &[live_dir.to_path_buf()],
        std::time::Duration::from_secs(3600),
    );
    assert_eq!(young, Swept::default());
    let swept = sweep_leaked(
        &env,
        base.path(),
        &[live_dir.to_path_buf()],
        std::time::Duration::ZERO,
    );
    assert_eq!(
        swept,
        Swept {
            dirs: 1,
            sockets: 1
        },
        "{swept:?}"
    );
    assert!(!dead.exists() && live.exists() && odd.exists());
    assert!(!one_off.exists(), "the leaked one-off dir is gone");
    assert!(
        stranger.join("keep.txt").exists(),
        "a dir with other files stays"
    );
}

fn ensure_private_dir_all(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
}
