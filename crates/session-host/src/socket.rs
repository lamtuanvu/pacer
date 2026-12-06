//! Unix socket path sizing (`src/session/host.ts:31-37`).
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const UNIX_SUN_PATH_LIMIT: usize = 104;

/// Returns `dir/session.sock` when its UTF-8/byte path fits within Unix `sun_path` (< 104 bytes),
/// otherwise creates a private `0700` directory `$TMPDIR/pacer-<uid>` and returns `<root>/<sha256[:12]>.sock`.
pub fn socket_path(dir: &Path) -> io::Result<PathBuf> {
    let direct = dir.join("session.sock");
    let direct_len = path_byte_len(&direct);
    if direct_len < UNIX_SUN_PATH_LIMIT {
        return Ok(direct);
    }

    #[cfg(unix)]
    let uid_text = nix::unistd::Uid::current().as_raw().to_string();
    #[cfg(not(unix))]
    let uid_text = String::from("user");

    let root = std::env::temp_dir().join(format!("pacer-{uid_text}"));
    ensure_private_dir(&root)?;

    let mut hasher = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hasher.update(dir.as_os_str().as_bytes());
    }
    #[cfg(not(unix))]
    {
        hasher.update(dir.to_string_lossy().as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    let short = digest.get(..12).unwrap_or(&digest);
    Ok(root.join(format!("{short}.sock")))
}

fn path_byte_len(path: &Path) -> usize {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().len()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().len()
    }
}

fn ensure_private_dir(root: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match fs::DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => {
                fs::create_dir_all(root)?;
            }
        }
        let meta = fs::symlink_metadata(root)?;
        if !meta.is_dir() || meta.uid() != nix::unistd::Uid::current().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "session socket root is not an owned directory",
            ));
        }
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(root)?;
    }
    Ok(())
}
