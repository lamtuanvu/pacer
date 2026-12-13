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
    candidates_in(env, Path::new("/tmp"))
}

/// [`candidates`] with the base of the shared last-resort directory given (`/tmp` in production).
pub fn candidates_in(env: &dyn Fn(&str) -> Option<String>, shared_base: &Path) -> Vec<PathBuf> {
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
    out.push(shared_base.join(name));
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

/// What a sweep removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Swept {
    /// One-off `pacer-<uid>-<32 hex>` directories.
    pub dirs: usize,
    /// Stale sockets in the shared `pacer-<uid>` directories.
    pub sockets: usize,
}

fn is_socket_name(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".sock")?;
    (stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit())).then_some(stem)
}

fn old_enough(meta: &std::fs::Metadata, min_age: std::time::Duration) -> bool {
    meta.modified()
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age >= min_age)
}

/// The socket names of attempts that are alive: the run directories the caller knows are
/// running, and every live `_attempt <dir>` wrapper in the process table (another service's
/// attempts count: their sockets are not ours to remove).
fn live_socket_names(live_run_dirs: &[PathBuf]) -> Option<std::collections::HashSet<String>> {
    let mut names: std::collections::HashSet<String> =
        live_run_dirs.iter().map(|d| socket_name(d)).collect();
    for row in crate::procs::table()? {
        if row.is_dead() {
            continue;
        }
        if let Some((_, dir)) = row.command.rsplit_once(" _attempt ") {
            names.insert(socket_name(Path::new(dir.trim())));
        }
    }
    Some(names)
}

/// Sweeps what a wrapper that was SIGKILLed, or a launch that failed after `prepare`, leaves
/// behind (S1.4 R3): stale `<16 hex>.sock` files in the shared runtime directories, and
/// one-off fallback directories under `tmp_base`. Only strictly named entries that are ours
/// (`lstat` owner, not a symlink), at least `min_age` old and belonging to no live attempt are
/// removed. The process table is the evidence of liveness: a socket is never connected to, so a
/// live service's connection is never disturbed. Without a process table nothing is removed.
pub fn sweep_leaked(
    env: &dyn Fn(&str) -> Option<String>,
    tmp_base: &Path,
    live_run_dirs: &[PathBuf],
    min_age: std::time::Duration,
) -> Swept {
    let mut swept = Swept::default();
    let Some(live) = live_socket_names(live_run_dirs) else {
        return swept;
    };
    let me = uid();
    for dir in candidates_in(env, tmp_base) {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.file_type().is_dir() || meta.uid() != me {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(is_socket_name) else {
                continue;
            };
            let Ok(m) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let _ = stem;
            if m.uid() == me
                && !m.file_type().is_symlink()
                && !m.file_type().is_dir()
                && old_enough(&m, min_age)
                && !live.contains(name.to_str().unwrap_or(""))
                && std::fs::remove_file(entry.path()).is_ok()
            {
                swept.sockets += 1;
            }
        }
    }
    let prefix = format!("pacer-{me}-");
    let Ok(entries) = std::fs::read_dir(tmp_base) else {
        return swept;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let one_off = name
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        if !one_off {
            continue;
        }
        let path = entry.path();
        let Ok(m) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !m.file_type().is_dir()
            || m.uid() != me
            || m.mode() & 0o077 != 0
            || !old_enough(&m, min_age)
        {
            continue;
        }
        let Ok(inner) = std::fs::read_dir(&path) else {
            continue;
        };
        let files: Vec<_> = inner.flatten().collect();
        // Only sockets, none alive: anything else in it is not ours to delete.
        let ours = files.iter().all(|f| {
            f.file_name()
                .to_str()
                .is_some_and(|n| is_socket_name(n).is_some())
        });
        let busy = files
            .iter()
            .any(|f| f.file_name().to_str().is_some_and(|n| live.contains(n)));
        if !ours || busy {
            continue;
        }
        for f in &files {
            let _ = std::fs::remove_file(f.path());
        }
        if std::fs::remove_dir(&path).is_ok() {
            swept.dirs += 1;
        }
    }
    swept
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
}
