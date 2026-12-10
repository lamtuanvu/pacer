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
        match ensure_private_dir(&dir) {
            Ok(()) => return Ok(path),
            Err(ExecError::Invalid(e)) => why.push(e),
            Err(e) => why.push(format!("{}: {e}", dir.display())),
        }
    }
    Err(invalid(format!(
        "no usable runtime directory for the control socket ({})",
        why.join("; ")
    )))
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
}
