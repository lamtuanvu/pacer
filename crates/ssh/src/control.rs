//! The private folder for pacer's own OpenSSH multiplexing sockets (`src/remote/ssh.ts`).

use crate::error::{Result, SshError};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Where the sockets for a pacer home live, without creating anything. `short` means the
/// folder is outside the home because OpenSSH expands `%C` to 40 hex bytes and macOS rejects
/// socket paths of 104 bytes or more.
pub fn control_dir_path(pacer_home: &Path, uid: u32) -> (PathBuf, bool) {
    let home_dir = pacer_home.join("ssh");
    let probe = home_dir.join(format!("cm-{}", "f".repeat(40)));
    let short = probe.as_os_str().len() >= 104;
    if short {
        let digest = hex(&Sha256::digest(pacer_home.as_os_str().as_encoded_bytes()));
        (
            PathBuf::from("/tmp").join(format!("pacer-ssh-{uid}-{}", &digest[..16])),
            true,
        )
    } else {
        (home_dir, false)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Create the folder (mode 0700, owned by this user) and return the `ControlPath` template.
pub fn control_path(pacer_home: &Path) -> Result<String> {
    let uid = nix::unistd::getuid().as_raw();
    let (dir, short) = control_dir_path(pacer_home, uid);
    if short {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let entry = fs::symlink_metadata(&dir)?;
        if !entry.is_dir() || entry.uid() != uid || entry.mode() & 0o077 != 0 {
            return Err(SshError::Io(
                "SSH control directory is not private and owned by this user".into(),
            ));
        }
    } else {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    let path = dir.join("cm-%C");
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| SshError::Io("control path is not UTF-8".into()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn short_homes_keep_sockets_inside() {
        let (dir, short) = control_dir_path(Path::new("/h/.pacer"), 501);
        assert!(!short);
        assert_eq!(dir, Path::new("/h/.pacer/ssh"));
    }

    #[test]
    fn long_homes_move_to_a_short_private_folder() {
        let home = PathBuf::from(format!("/{}", "a".repeat(80)));
        let (dir, short) = control_dir_path(&home, 501);
        assert!(short);
        let name = dir.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(name.starts_with("pacer-ssh-501-") && name.len() == "pacer-ssh-501-".len() + 16);
    }

    #[test]
    fn the_folder_is_created_private() {
        let tmp = tempfile::tempdir().unwrap();
        let path = control_path(tmp.path()).unwrap();
        assert!(path.ends_with("/cm-%C"));
        let dir = Path::new(&path).parent().unwrap().to_owned();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    }
}
