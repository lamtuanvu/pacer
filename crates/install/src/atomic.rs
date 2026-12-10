//! The atomic file kit: write a temp file next to the target, fsync it, set its mode
//! explicitly, rename it over the target, fsync the directory.
//!
//! A reader sees the old file or the complete new one, never a partial one, and a crash after
//! the call returns cannot undo the rename. Every call takes the [`Guard`] and checks it before
//! touching the disk, so a refused call writes nothing. A target that is a symlink is replaced
//! by the new file (the link is not followed), so the link's destination is never modified.
//!
//! Recorded limit: the guard resolves a path once and the write resolves it again by name, so a
//! parent directory swapped for a symlink in between would redirect the write. The threat model
//! is accidental damage; pinning the parent by file descriptor would close it.
use crate::guard::Guard;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Write `bytes` to `path` with permission bits exactly `mode` (not reduced by the umask).
pub fn write_atomic(guard: &Guard, path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    guard.check_path(path, "write a file")?;
    stage_and_rename(path, mode, |file| file.write_all(bytes))
}

/// Replace `path` with a copy of `source`, with permission bits exactly `mode`. The copy is
/// staged next to `path`, so a kill leaves the old file intact.
pub fn copy_atomic(guard: &Guard, source: &Path, path: &Path, mode: u32) -> io::Result<()> {
    guard.check_path(path, "copy a file")?;
    stage_and_rename(path, mode, |file| {
        io::copy(&mut fs::File::open(source)?, file).map(|_| ())
    })
}

/// A backup of `source` at `backup`: a hard link when the filesystem allows it (the backup
/// keeps the old inode when `source` is renamed over), else an atomic copy. An existing
/// `backup` is replaced.
pub fn link_or_copy(guard: &Guard, source: &Path, backup: &Path) -> io::Result<()> {
    guard.check_path(backup, "back up a file")?;
    // A hard link to a protected file would give a second name to the real inode.
    guard.check_path(source, "back up from")?;
    let tmp = temporary(backup);
    match fs::hard_link(source, &tmp) {
        Ok(()) => {
            if let Err(error) = fs::rename(&tmp, backup) {
                let _ = fs::remove_file(&tmp);
                return Err(error);
            }
            sync_dir(backup)
        }
        Err(_) => {
            let mode = fs::metadata(source)?.permissions().mode() & 0o7777;
            copy_atomic(guard, source, backup, mode)
        }
    }
}

/// Point the symlink `link` at `target`, replacing whatever is at `link` in one rename.
pub fn symlink_atomic(guard: &Guard, target: &Path, link: &Path) -> io::Result<()> {
    guard.check_path(link, "link a file")?;
    let tmp = temporary(link);
    std::os::unix::fs::symlink(target, &tmp)?;
    if let Err(error) = fs::rename(&tmp, link) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    sync_dir(link)
}

/// Create `path` and any missing parents, each created directory with permission bits `mode`.
pub fn ensure_dir(guard: &Guard, path: &Path, mode: u32) -> io::Result<()> {
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a directory path must not contain `..`",
        ));
    }
    guard.check_path(path, "create a directory")?;
    let mut missing = Vec::new();
    let mut cursor = Some(path);
    while let Some(dir) = cursor {
        if dir.as_os_str().is_empty() || fs::symlink_metadata(dir).is_ok() {
            break;
        }
        missing.push(dir);
        cursor = dir.parent();
    }
    for dir in missing.into_iter().rev() {
        guard.check_path(dir, "create a directory")?;
        match fs::DirBuilder::new().mode(mode).create(dir) {
            Ok(()) => {
                fs::set_permissions(dir, fs::Permissions::from_mode(mode))?;
                sync_dir(dir)?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Remove one file or symlink (not a directory). A missing file is not an error.
pub fn remove_file(guard: &Guard, path: &Path) -> io::Result<()> {
    guard.check_path(path, "remove a file")?;
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(()) => sync_dir(path),
    }
}

fn stage_and_rename(
    path: &Path,
    mode: u32,
    fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = temporary(path);
    let staged = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        fill(&mut file)?;
        // The create mode is subject to the umask; set the exact bits on the open file.
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(error) = staged {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    sync_dir(path)
}

fn sync_dir(path: &Path) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(dir)?.sync_all()
}

fn temporary(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    // Keep the temp name well under NAME_MAX whatever the target's name length.
    let stem = path.file_name().unwrap_or_default().to_string_lossy();
    let mut cut = stem.len().min(64);
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut name = std::ffi::OsString::from(&stem[..cut]);
    name.push(format!(
        ".{}.{nonce}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests;
