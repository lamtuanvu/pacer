//! The short runtime directory for control sockets (SEC-7).
//!
//! `sun_path` is 104 bytes on macOS and test homes under `/var/folders/...`
//! exceed it, so sockets live in `<base>/pacer-<uid>/`. `base` is, in order,
//! `$PACER_RUNTIME_DIR` (used as the directory itself), `$TMPDIR`,
//! `$XDG_RUNTIME_DIR`, then `/tmp`. The base is caller-controlled, so the
//! `lstat` check of owner, type and mode carries the weight: a directory that
//! is not ours, not a directory or group/world accessible is never used.

use crate::error::{ExecError, Result, invalid};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// A socket path longer than this fails the launch (sun_path is 104).
pub const MAX_SOCKET_PATH: usize = 100;

fn uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// Create the directory if it is missing, then require that it is a real
/// directory (no symlink), owned by us, mode 0700.
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(invalid(format!(
            "{} is not a directory (or is a symlink)",
            dir.display()
        )));
    }
    if meta.uid() != uid() {
        return Err(invalid(format!(
            "{} is owned by another user",
            dir.display()
        )));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(invalid(format!(
            "{} is accessible to other users (mode {:o})",
            dir.display(),
            meta.mode() & 0o777
        )));
    }
    Ok(())
}

/// The directory that holds the runtime directory must not let another user
/// replace it: owned by us or root, and if group/world writable then sticky
/// (like `/tmp`). Symlinks to such a directory are fine (`/tmp` itself is one
/// on macOS); the directory we create inside it is checked with `lstat`.
fn check_base(base: &Path) -> Result<()> {
    let meta = std::fs::metadata(base)?;
    if !meta.is_dir() {
        return Err(invalid(format!("{} is not a directory", base.display())));
    }
    if meta.uid() != uid() && meta.uid() != 0 {
        return Err(invalid(format!(
            "{} is owned by another user",
            base.display()
        )));
    }
    if meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0 {
        return Err(invalid(format!(
            "{} is writable by others and not sticky",
            base.display()
        )));
    }
    Ok(())
}

/// The last resort (N7): an unpredictable name, created fresh, so a squatter
/// cannot have planted the directory first.
fn fallback_dir(name: &str) -> Result<PathBuf> {
    use std::io::Read;
    let mut random = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let dir = Path::new("/tmp").join(format!("pacer-{}-{}", uid(), hex::encode(random)));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    ensure_private_dir(&dir)?;
    let path = dir.join(name);
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(invalid("the fallback socket path is over 100 bytes"));
    }
    Ok(path)
}

/// Remove the socket's directory when it is a one-off fallback directory
/// (`pacer-<uid>-<32 hex>`), so they do not pile up in `/tmp` (R3). Anything
/// else is the shared per-user directory and stays.
pub fn remove_fallback_dir(socket: &Path) {
    let Some(parent) = socket.parent() else {
        return;
    };
    let prefix = format!("pacer-{}-", uid());
    let one_off = parent
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(&prefix))
        .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    if one_off {
        let _ = std::fs::remove_file(socket);
        let _ = std::fs::remove_dir(parent);
    }
}

/// The candidate runtime directories, in order, for this environment.
pub fn candidates(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let name = format!("pacer-{}", uid());
    let mut out = Vec::new();
    if let Some(dir) = env("PACER_RUNTIME_DIR").filter(|v| Path::new(v).is_absolute()) {
        out.push(PathBuf::from(dir));
    }
    for var in ["TMPDIR", "XDG_RUNTIME_DIR"] {
        if let Some(base) = env(var).filter(|v| Path::new(v).is_absolute()) {
            out.push(Path::new(&base).join(&name));
        }
    }
    out.push(Path::new("/tmp").join(name));
    out
}

/// `<runtime dir>/<first 16 hex of sha256(run dir)>.sock`.
pub fn socket_name(run_dir: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(run_dir.as_os_str().as_bytes());
    format!("{}.sock", hex::encode(&digest[..8]))
}

/// Choose and create the runtime directory for `run_dir`'s socket from the
/// given environment. The first candidate that is secure and yields a path of
/// at most 100 bytes wins; if none does the launch fails (nothing has spawned).
pub fn socket_path_in(run_dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let name = socket_name(run_dir);
    let mut why = Vec::new();
    for dir in candidates(env) {
        let path = dir.join(&name);
        if path.as_os_str().as_bytes().len() > MAX_SOCKET_PATH {
            why.push(format!(
                "{}: path over {MAX_SOCKET_PATH} bytes",
                dir.display()
            ));
            continue;
        }
        let checked = dir
            .parent()
            .map_or(Ok(()), check_base)
            .and_then(|()| ensure_private_dir(&dir));
        match checked {
            Ok(()) => return Ok(path),
            Err(ExecError::Invalid(e)) => why.push(e),
            Err(e) => why.push(format!("{}: {e}", dir.display())),
        }
    }
    match fallback_dir(&name) {
        Ok(path) => Ok(path),
        Err(e) => Err(invalid(format!(
            "no usable runtime directory for the control socket ({}; fallback: {e})",
            why.join("; ")
        ))),
    }
}

pub fn socket_path(run_dir: &Path) -> Result<PathBuf> {
    socket_path_in(run_dir, &|k| std::env::var(k).ok())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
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
        let path =
            socket_path_in(Path::new("/some/run/dir"), &env_of(&[("TMPDIR", base)])).unwrap();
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
}
