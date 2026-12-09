//! Read-only view of the one native update journal an old version's update helper
//! launched this desktop for, used only to pick bundled shell copy during that launch.
//!
//! This module never writes, locks, renames or removes anything. It opens every path
//! component without following symlinks and accepts only private files and directories
//! owned by this user, the same checks the native update store applies. Any doubt about
//! a file returns `false`, so the caller keeps its existing page. A result selects copy
//! only. It is never authority for an update, recovery or service effect.
use pacer_desktop::ota::{
    journal::{Journal, TransactionState},
    wire::{AdapterCommand, Installation, WireMessage},
    PreparedManifest,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{File, Metadata},
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
};

const MAX_FILE_BYTES: u64 = 1_048_576;

/// Identifies this desktop's installation in a manifest target.
pub struct ThisInstallation {
    pub home: PathBuf,
    pub app: PathBuf,
    pub port: u16,
}

/// Unreadable, foreign or inconsistent state. Callers fall back to their existing page.
#[derive(Debug)]
struct Uncertain;
type Checked<T> = Result<T, Uncertain>;

fn require(value: bool) -> Checked<()> {
    if value {
        Ok(())
    } else {
        Err(Uncertain)
    }
}
fn euid() -> u32 {
    unsafe { libc::geteuid() }
}
fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn open_at(dir: &File, name: &str, flags: i32) -> std::io::Result<File> {
    let name = CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
fn metadata(file: &File) -> Checked<Metadata> {
    file.metadata().map_err(|_| Uncertain)
}
fn private_dir(dir: &File) -> Checked<()> {
    let meta = metadata(dir)?;
    require(meta.is_dir() && meta.uid() == euid() && meta.mode() & 0o7777 == 0o700)
}
fn same(a: &Metadata, b: &Metadata) -> Checked<()> {
    require(a.dev() == b.dev() && a.ino() == b.ino())
}
/// Walks from `/` without following any symlink, like the native store.
fn open_path(path: &Path) -> Checked<File> {
    require(path.is_absolute())?;
    let mut dir = File::open("/").map_err(|_| Uncertain)?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let part = std::str::from_utf8(part.as_bytes()).map_err(|_| Uncertain)?;
                dir = open_at(&dir, part, libc::O_DIRECTORY).map_err(|_| Uncertain)?;
            }
            _ => return Err(Uncertain),
        }
    }
    Ok(dir)
}
fn child_dir(dir: &File, name: &str) -> Checked<File> {
    let child = open_at(dir, name, libc::O_DIRECTORY).map_err(|_| Uncertain)?;
    private_dir(&child)?;
    Ok(child)
}

/// A private, single-link file of this user. `Ok(None)` only when it does not exist.
fn read_private(dir: &File, name: &str) -> Checked<Option<Vec<u8>>> {
    let file = match open_at(dir, name, 0) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Uncertain),
    };
    let before = metadata(&file)?;
    require(
        before.is_file()
            && before.nlink() == 1
            && before.uid() == euid()
            && before.mode() & 0o7777 == 0o600
            && before.len() <= MAX_FILE_BYTES,
    )?;
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Uncertain)?;
    let after = metadata(&file)?;
    same(&before, &after)?;
    require(
        bytes.len() as u64 == before.len()
            && after.len() == before.len()
            && after.mtime() == before.mtime()
            && after.mtime_nsec() == before.mtime_nsec()
            && after.ctime() == before.ctime()
            && after.ctime_nsec() == before.ctime_nsec(),
    )?;
    Ok(Some(bytes))
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `$PACER_HOME/desktop-updates/native`, or `Ok(None)` when no update was ever prepared.
fn native_root(this: &ThisInstallation) -> Checked<Option<File>> {
    require(this.home.canonicalize().map_err(|_| Uncertain)? == this.home)?;
    let home = open_path(&this.home)?;
    let meta = metadata(&home)?;
    require(meta.is_dir() && meta.uid() == euid() && meta.mode() & 0o7022 == 0)?;
    let mut dir = home;
    for name in ["desktop-updates", "native"] {
        match open_at(&dir, name, libc::O_DIRECTORY) {
            Ok(child) => {
                private_dir(&child)?;
                dir = child;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Uncertain),
        }
    }
    Ok(Some(dir))
}

fn matches_this(target: &Installation, this: &ThisInstallation) -> bool {
    Path::new(&target.app_path) == this.app
        && Path::new(&target.pacer_home) == this.home
        && target.port == this.port
        && target.owner_uid == u64::from(euid())
}

/// Whether the helper launched this desktop to restore the previous version: the ticket's
/// transaction belongs to this installation, is restoring or restored, and this desktop
/// is its old release rather than the candidate.
pub fn restoration_launch(
    this: &ThisInstallation,
    installation: &str,
    transaction: &str,
    desktop_version: &str,
) -> bool {
    let check = || -> Checked<bool> {
        require(identifier(installation) && identifier(transaction))?;
        let native = native_root(this)?.ok_or(Uncertain)?;
        let dir = child_dir(&child_dir(&native, installation)?, transaction)?;
        let bytes = read_private(&dir, "prepared.json")?.ok_or(Uncertain)?;
        // One directory never holds both an update and an adoption.
        require(read_private(&dir, "adoption-prepared.json")?.is_none())?;
        let manifest: PreparedManifest = serde_json::from_slice(&bytes).map_err(|_| Uncertain)?;
        AdapterCommand::Install {
            binding: manifest.binding.clone(),
            target: manifest.target.clone(),
            candidate: manifest.candidate.clone(),
        }
        .validate()
        .map_err(|_| Uncertain)?;
        require(
            manifest.schema == 1
                && manifest.target.id == installation
                && manifest.binding.installation_id == installation
                && manifest.transaction_id() == transaction,
        )?;
        let journal = read_private(&dir, "journal.json")?.ok_or(Uncertain)?;
        let journal: Journal = serde_json::from_slice(&journal).map_err(|_| Uncertain)?;
        journal
            .validate(&manifest, &digest(&bytes))
            .map_err(|_| Uncertain)?;
        Ok(matches_this(&manifest.target, this)
            && matches!(
                journal.state,
                TransactionState::Restoring | TransactionState::Restored
            )
            && desktop_version == manifest.target.version
            && desktop_version != manifest.candidate.version)
    };
    check().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn takeover_manifest_is_not_an_update() {
        let bytes = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/fixtures/desktop-update/takeover-manifest.json"));
        assert!(serde_json::from_slice::<PreparedManifest>(bytes).is_err());
        let fixture = fixture();
        let path = private_dirs(&fixture, "inst", "fixture-tx");
        write(&path.join("prepared.json"), bytes);
        assert!(!restoration_launch(&fixture.this, "inst", "fixture-tx", "1.0.0"));
    }
    use pacer_desktop::ota::{
        journal::OriginalBundleProof,
        wire::{AuthorizationKind, InstallAuthorization},
        AwakeStamp,
    };
    use serde_json::{json, Value};
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        this: ThisInstallation,
    }
    fn mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    fn fixture() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        std::fs::create_dir(&home).unwrap();
        mode(&home, 0o700);
        let this = ThisInstallation {
            home,
            app: root.join("pacer.app"),
            port: 7433,
        };
        Fixture {
            _temp: temp,
            root,
            this,
        }
    }
    fn private_dirs(fixture: &Fixture, installation: &str, transaction: &str) -> PathBuf {
        let mut path = fixture.this.home.clone();
        for part in ["desktop-updates", "native", installation, transaction] {
            path = path.join(part);
            if !path.exists() {
                std::fs::create_dir(&path).unwrap();
                mode(&path, 0o700);
            }
        }
        path
    }
    fn write(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        mode(path, 0o600);
    }
    fn fixture_json() -> Value {
        serde_json::from_str(include_str!(
            "../../../test/fixtures/desktop-update/journal.json"
        ))
        .unwrap()
    }
    /// A valid update transaction for `fixture`'s installation in `state`.
    fn update(
        fixture: &Fixture,
        installation: &str,
        transaction: &str,
        state: TransactionState,
    ) -> PathBuf {
        let mut value = fixture_json();
        let prepared = &mut value["prepared"];
        prepared["binding"]["installationId"] = json!(installation);
        prepared["binding"]["transactionId"] = json!(transaction);
        prepared["target"]["id"] = json!(installation);
        prepared["target"]["appPath"] = json!(fixture.this.app.to_str().unwrap());
        prepared["target"]["pacerHome"] = json!(fixture.this.home.to_str().unwrap());
        prepared["target"]["port"] = json!(fixture.this.port);
        prepared["target"]["ownerUid"] = json!(euid());
        prepared["oldServiceExecutable"] = json!(format!(
            "{}/Contents/Resources/pacer",
            fixture.this.app.display()
        ));
        let manifest: PreparedManifest = serde_json::from_value(prepared.clone()).unwrap();
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let mut journal: Journal = serde_json::from_value(value["journal"].clone()).unwrap();
        journal.manifest_sha256 = digest(&bytes);
        journal.state = state;
        if matches!(
            state,
            TransactionState::Installing | TransactionState::Restoring
        ) {
            journal.authorization = Some(InstallAuthorization {
                binding: manifest.binding.clone(),
                kind: AuthorizationKind::AuthorizeInstall,
                reservation_id: transaction.into(),
                journal_sha256: digest(&bytes),
            });
        }
        if state == TransactionState::Restored {
            journal.unchanged_original = Some(OriginalBundleProof {
                sha256: manifest.old_bundle_backup.sha256.clone(),
                observed_at: AwakeStamp {
                    boot_id: "boot-one".into(),
                    millis: 10,
                },
            });
        }
        journal.validate(&manifest, &digest(&bytes)).unwrap();
        let dir = private_dirs(fixture, installation, transaction);
        write(&dir.join("prepared.json"), &bytes);
        write(
            &dir.join("journal.json"),
            &serde_json::to_vec(&journal).unwrap(),
        );
        dir
    }
    fn restoring(fixture: &Fixture) -> bool {
        restoration_launch(&fixture.this, "inst", "tx-1", "1.0.0")
    }

    #[test]
    fn unsafe_or_invalid_files_fail_closed_without_changing_them() {
        let cases: [(&str, fn(&Path)); 7] = [
            ("group-readable journal", |dir| {
                mode(&dir.join("journal.json"), 0o640)
            }),
            ("non-private transaction directory", |dir| mode(dir, 0o755)),
            ("hard-linked journal", |dir| {
                std::fs::hard_link(dir.join("journal.json"), dir.join("copy")).unwrap()
            }),
            ("symlinked journal", |dir| {
                std::fs::rename(dir.join("journal.json"), dir.join("real")).unwrap();
                symlink(dir.join("real"), dir.join("journal.json")).unwrap();
            }),
            ("malformed journal", |dir| {
                write(&dir.join("journal.json"), b"{")
            }),
            ("journal for another manifest", |dir| {
                let mut journal: Value =
                    serde_json::from_slice(&std::fs::read(dir.join("journal.json")).unwrap())
                        .unwrap();
                journal["manifestSha256"] = json!("0".repeat(64));
                write(
                    &dir.join("journal.json"),
                    &serde_json::to_vec(&journal).unwrap(),
                );
            }),
            ("both manifest kinds", |dir| {
                std::fs::copy(
                    dir.join("prepared.json"),
                    dir.join("adoption-prepared.json"),
                )
                .unwrap();
                mode(&dir.join("adoption-prepared.json"), 0o600);
            }),
        ];
        for (name, damage) in cases {
            let fixture = fixture();
            let dir = update(&fixture, "inst", "tx-1", TransactionState::Restoring);
            assert!(restoring(&fixture), "{name}");
            damage(&dir);
            let before: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert!(!restoring(&fixture), "{name}");
            let after: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(before, after, "{name}: the read created or removed files");
            assert!(
                !dir.join(".lock").exists(),
                "{name}: the read created a lock"
            );
        }
    }

    #[test]
    fn symlinked_state_directories_fail_closed() {
        let fixture = fixture();
        let dir = update(&fixture, "inst", "tx-1", TransactionState::Restoring);
        let moved = fixture.root.join("moved");
        std::fs::rename(&dir, &moved).unwrap();
        symlink(&moved, &dir).unwrap();
        assert!(!restoring(&fixture));

        let fixture = self::fixture();
        update(&fixture, "inst", "tx-1", TransactionState::Restoring);
        let updates = fixture.this.home.join("desktop-updates");
        let moved = fixture.root.join("updates");
        std::fs::rename(&updates, &moved).unwrap();
        symlink(&moved, &updates).unwrap();
        assert!(!restoring(&fixture));
    }

    #[test]
    fn restoration_launch_needs_the_old_release_of_a_restoring_transaction() {
        let fixture = fixture();
        update(&fixture, "inst", "tx-1", TransactionState::Restoring);
        // The fixture's old release is 1.0.0; the candidate is 1.1.0.
        assert!(restoration_launch(&fixture.this, "inst", "tx-1", "1.0.0"));
        assert!(!restoration_launch(&fixture.this, "inst", "tx-1", "1.1.0"));
        assert!(!restoration_launch(&fixture.this, "inst", "tx-2", "1.0.0"));
        assert!(!restoration_launch(
            &fixture.this,
            "../inst",
            "tx-1",
            "1.0.0"
        ));
        let installing = self::fixture();
        update(&installing, "inst", "tx-1", TransactionState::Installing);
        assert!(!restoration_launch(
            &installing.this,
            "inst",
            "tx-1",
            "1.0.0"
        ));
        let other = ThisInstallation {
            home: fixture.this.home.clone(),
            app: fixture.root.join("Other.app"),
            port: fixture.this.port,
        };
        assert!(!restoration_launch(&other, "inst", "tx-1", "1.0.0"));
    }
}
