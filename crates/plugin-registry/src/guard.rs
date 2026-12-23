//! Plugin ids, folder layout and the mode checks of SEC-7.
//!
//! A plugin folder is written by the person, not by pacer, and its entry is run as the
//! user. The host therefore refuses anything another account could have changed: a
//! symlinked folder or file, a folder or file owned by someone else, and any group- or
//! other-writable folder, manifest or entry. Ids are the only path component taken from
//! outside, and the id alphabet has no separator or dot, so no id can climb out of the
//! plugins folder.

use std::{
    fs::{self, File, Metadata},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

/// The manifest file name inside a plugin folder.
pub const MANIFEST_FILE: &str = "pacer-plugin.json";
/// A manifest larger than this is refused unread.
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// Why an entry path is refused.
pub const ENTRY_REFUSAL: &str = "entry must be a relative path inside the plugin folder";

/// `[a-z0-9-]`, 2 to 64 characters, first character not a hyphen (the same rule the
/// plugin operations and the strategy validation apply).
pub fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn plugins_root(pacer_home: &Path) -> PathBuf {
    pacer_home.join("plugins")
}

pub fn log_dir(pacer_home: &Path) -> PathBuf {
    pacer_home.join("logs").join("plugins")
}

pub fn run_dir(pacer_home: &Path) -> PathBuf {
    pacer_home.join("run").join("plugins")
}

fn owner_ok(meta: &Metadata) -> bool {
    let me = nix::unistd::geteuid().as_raw();
    meta.uid() == me || meta.uid() == 0
}

fn describe(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "path".into(), |n| n.to_string_lossy().into_owned())
}

/// A real directory (not a link), owned by this user or root, writable by no one else.
pub fn check_dir(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("{} cannot be read: {e}", describe(path)))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "{} is a symbolic link (redirected)",
            describe(path)
        ));
    }
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", describe(path)));
    }
    if !owner_ok(&meta) {
        return Err(format!("{} belongs to another user", describe(path)));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} is writable by group or others (mode {:o}); run: chmod go-w on it",
            describe(path),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

fn check_file_meta(path: &Path, meta: &Metadata, executable: bool) -> Result<(), String> {
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", describe(path)));
    }
    if !owner_ok(meta) {
        return Err(format!("{} belongs to another user", describe(path)));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} is writable by group or others (mode {:o}); run: chmod go-w on it",
            describe(path),
            meta.mode() & 0o777
        ));
    }
    if executable && meta.mode() & 0o100 == 0 {
        return Err(format!("{} is not executable by its owner", describe(path)));
    }
    Ok(())
}

/// Open a regular file without following a final link, check it through the open
/// descriptor (so the check and the read see the same file) and read it whole, capped.
pub fn read_checked(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{} cannot be opened: {e}", describe(path)))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{} cannot be read: {e}", describe(path)))?;
    check_file_meta(path, &meta, false)?;
    if meta.len() > cap {
        return Err(format!("{} is larger than {cap} bytes", describe(path)));
    }
    let mut bytes = Vec::new();
    File::by_ref(&mut file)
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{} cannot be read: {e}", describe(path)))?;
    Ok(bytes)
}

/// `entry` with `.`, `..` and repeated separators resolved lexically, as Node's
/// `path.normalize` does (a trailing slash aside). A `..` that climbs out of the folder stays
/// in front; the folder itself is the empty string.
pub fn normalize(entry: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for part in entry.split('/') {
        match part {
            "" | "." => {}
            ".." if kept.last().is_some_and(|last| *last != "..") => {
                kept.pop();
            }
            other => kept.push(other),
        }
    }
    kept.join("/")
}

/// The entry path a manifest names, normalized: `./run.sh` and `a/../run.sh` are `run.sh`, as
/// TypeScript spawns them. Refused: an absolute path, one whose normal form starts with `..`
/// (TypeScript's rule), one that names the folder itself, a trailing slash, a NUL or a
/// backslash. The result has only plain components; containment is checked again after
/// resolution.
pub fn clean_relative(entry: &str) -> Result<PathBuf, String> {
    let normal = normalize(entry);
    if entry.starts_with('/')
        || entry.ends_with('/')
        || entry.contains(['\0', '\\'])
        || normal.is_empty()
        || normal.starts_with("..")
    {
        return Err(ENTRY_REFUSAL.into());
    }
    let path = PathBuf::from(normal);
    if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(ENTRY_REFUSAL.into());
    }
    Ok(path)
}

/// The runnable entry of the plugin folder `dir`: a regular executable file whose
/// resolved path stays inside the resolved folder, with every folder on the way
/// passing [`check_dir`] and the file passing the file checks. Returns the resolved
/// path, which is what the host spawns.
pub fn resolve_entry(dir: &Path, entry: &str) -> Result<PathBuf, String> {
    let relative = clean_relative(entry)?;
    let root = fs::canonicalize(dir).map_err(|e| format!("plugin folder cannot be read: {e}"))?;
    let mut walk = root.clone();
    let parts: Vec<_> = relative.components().collect();
    for (i, part) in parts.iter().enumerate() {
        walk.push(part);
        if i + 1 < parts.len() {
            check_dir(&walk)?;
        }
    }
    let meta = fs::symlink_metadata(&walk).map_err(|e| format!("entry cannot be read: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("entry is a symbolic link".into());
    }
    check_file_meta(&walk, &meta, true)?;
    let resolved = fs::canonicalize(&walk).map_err(|e| format!("entry cannot be read: {e}"))?;
    if !resolved.starts_with(&root) {
        return Err("entry resolves outside the plugin folder".into());
    }
    Ok(resolved)
}
