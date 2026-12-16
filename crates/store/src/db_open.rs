//! The one way to open `state/tasks.db` by path: the final component is never a symbolic link
//! (`SQLITE_OPEN_NOFOLLOW`, which also refuses symlinked ancestors, so the parent directory is
//! resolved first and only the file name is checked). Every opener, in this crate and outside it,
//! goes through these two functions.
use rusqlite::{Connection, OpenFlags, ffi};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn cannot_open(message: String) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CANTOPEN), Some(message))
}

/// `path` with its directory resolved and its file name left as it is.
pub(crate) fn unfollowed(path: &Path) -> rusqlite::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| cannot_open(format!("{} has no file name", path.display())))?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let parent = fs::canonicalize(parent.unwrap_or(Path::new(".")))
        .map_err(|error| cannot_open(format!("{}: {error}", path.display())))?;
    Ok(parent.join(name))
}

/// Opens an existing store read-write (the file is created only with `create`), refusing a
/// symbolic link.
pub fn open_read_write(path: &Path, create: bool) -> rusqlite::Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    Connection::open_with_flags(unfollowed(path)?, flags)
}

/// Opens an existing store read-only, refusing a symbolic link.
pub fn open_read(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        unfollowed(path)?,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::os::unix::fs::symlink;

    fn database(path: &Path) {
        let db = Connection::open(path).unwrap();
        db.execute_batch("CREATE TABLE t(x)").unwrap();
    }

    #[test]
    fn read_write_opens_a_regular_file_and_refuses_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.db");
        database(&real);
        // A symlinked ancestor is resolved, not refused.
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias).unwrap();
        open_read_write(&alias.join("real.db"), false).unwrap();
        // A symlinked file is refused, and nothing is created through it.
        let link = dir.path().join("link.db");
        symlink(&real, &link).unwrap();
        assert!(open_read_write(&link, false).is_err());
        let dangling = dir.path().join("dangling.db");
        symlink(dir.path().join("created-through-link.db"), &dangling).unwrap();
        assert!(open_read_write(&dangling, true).is_err());
        assert!(!dir.path().join("created-through-link.db").exists());
        // Without `create` a missing file stays missing.
        assert!(open_read_write(&dir.path().join("none.db"), false).is_err());
        assert!(!dir.path().join("none.db").exists());
        assert!(open_read_write(&dir.path().join("none.db"), true).is_ok());
    }

    #[test]
    fn read_opens_a_regular_file_and_refuses_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.db");
        database(&real);
        open_read(&real).unwrap();
        let link = dir.path().join("link.db");
        symlink(&real, &link).unwrap();
        assert!(open_read(&link).is_err());
        assert!(open_read(&dir.path().join("none.db")).is_err());
    }
}
