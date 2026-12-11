//! Read-only access to the private records the helper writes under
//! `$PACER_HOME/desktop-updates/native/<installation>/<transaction>/` (`nativeTransactionDirectory`
//! and `privateNativeBytes` in `src/update/desktop/native-record.ts`). The helper is the only
//! writer; the service never follows a link, never reads a shared or hard-linked file and never
//! reads more than the cap. Path parts are identifiers, never helper-supplied paths.
use crate::validate::identifier;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Cap of one native record (`privateNativeBytes`).
pub const MAX_RECORD_BYTES: u64 = 262_144;
/// Cap of a recovery helper image (`nativeRecoveryHelper`).
pub const MAX_HELPER_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("native transaction authority could not be verified")]
pub struct Denied;

fn private_dir(path: &Path) -> Result<(), Denied> {
    let meta = path.symlink_metadata().map_err(|_| Denied)?;
    if !meta.is_dir() || meta.uid() != crate::peer::own_uid() || meta.mode() & 0o077 != 0 {
        return Err(Denied);
    }
    Ok(())
}

/// The transaction directory, every part checked: a real directory, ours, mode 0700 or
/// narrower, no link anywhere from the canonical home down.
pub fn transaction_dir(
    home: &Path,
    installation_id: &str,
    transaction_id: &str,
) -> Result<PathBuf, Denied> {
    if !identifier(installation_id) || !identifier(transaction_id) {
        return Err(Denied);
    }
    let mut path = home.canonicalize().map_err(|_| Denied)?;
    for part in ["desktop-updates", "native", installation_id, transaction_id] {
        path.push(part);
        private_dir(&path)?;
    }
    Ok(path)
}

fn open_private(path: &Path, cap: u64) -> Result<File, Denied> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Denied)?;
    let meta = file.metadata().map_err(|_| Denied)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != crate::peer::own_uid()
        || meta.mode() & 0o077 != 0
        || meta.len() > cap
    {
        return Err(Denied);
    }
    Ok(file)
}

/// The bytes of one private record and their SHA-256 (the `journalSha256` of `prepared`).
pub fn read_record(dir: &Path, name: &str) -> Result<(Vec<u8>, String), Denied> {
    if !identifier(name.trim_end_matches(".json")) || name.contains('/') {
        return Err(Denied);
    }
    let file = open_private(&dir.join(name), MAX_RECORD_BYTES)?;
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Denied)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(Denied);
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    Ok((bytes, digest))
}

/// Checks the recovery helper the transaction recorded: a private, executable, unlinked-once
/// file in the transaction directory whose SHA-256 is the recorded one.
pub fn recovery_helper(dir: &Path, sha256: &str) -> Result<PathBuf, Denied> {
    if !crate::validate::hash(sha256) {
        return Err(Denied);
    }
    let path = dir.join("pacer-update-helper");
    let mut file = open_private(&path, MAX_HELPER_BYTES)?;
    let mode = file.metadata().map_err(|_| Denied)?.mode();
    if mode & 0o100 == 0 {
        return Err(Denied);
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 65536];
    let mut total = 0_u64;
    loop {
        let count = file.read(&mut buffer).map_err(|_| Denied)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_HELPER_BYTES {
            return Err(Denied);
        }
        hasher.update(&buffer[..count]);
    }
    if format!("{:x}", hasher.finalize()) != sha256 {
        return Err(Denied);
    }
    Ok(path)
}

#[cfg(test)]
#[path = "tests/journal.rs"]
mod tests;
