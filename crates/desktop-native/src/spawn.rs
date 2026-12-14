//! Stages a verified helper copy and starts it as a direct child of the service
//! (`createNativePipeFactory` in `src/update/desktop/native-provider.ts`, the non-paired path).
//!
//! The helper accepts a single-process service when its `getppid()` equals the
//! `bootstrap.service.pid` and the canonical `bootstrap.executable` is the verified service
//! executable (`Bootstrap::verify_parent` in `ota/helper.rs`). So the service spawns the helper
//! itself, never through a shell, with a fixed environment, and writes the bootstrap as the
//! first stdin frame. The staged copy lives in a fresh private command directory and is removed
//! when the helper exits.
use crate::adapter::Bootstrap;
use crate::peer::{CodeIdentity, Role, process_details};
use crate::pipe::{HelperIdentity, HelperPipe, HelperProcess};
use crate::{ProcessIdentity, frame};
use std::fs::DirBuilder;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The helper inside a desktop bundle.
pub const BUNDLED_HELPER: &str = "Contents/Resources/pacer-update-helper";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SpawnError {
    /// A directory under `PACER_HOME` is not private (link, foreign owner, open mode).
    #[error("pacer's data folder failed integrity verification")]
    DataFolder,
    /// The helper image or process failed its code or identity check.
    #[error("desktop update helper failed integrity verification")]
    Integrity,
    /// Local storage refused the copy (disk full, read-only, permission).
    #[error("desktop update helper could not be staged")]
    Storage,
    #[error("desktop update helper could not be started")]
    Unavailable,
}

/// A helper staged in `<home>/desktop-updates/native/<installation>/commands/<uuid>/`.
#[derive(Debug)]
pub struct Staged {
    pub helper: PathBuf,
    pub directory: PathBuf,
}

impl Staged {
    fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn storage(error: &std::io::Error) -> SpawnError {
    use std::io::ErrorKind::*;
    match error.raw_os_error() {
        Some(code)
            if [
                nix::libc::ENOSPC,
                nix::libc::EDQUOT,
                nix::libc::EROFS,
                nix::libc::EACCES,
                nix::libc::EPERM,
                nix::libc::EIO,
            ]
            .contains(&code) =>
        {
            SpawnError::Storage
        }
        _ if matches!(
            error.kind(),
            StorageFull | ReadOnlyFilesystem | PermissionDenied
        ) =>
        {
            SpawnError::Storage
        }
        _ => SpawnError::Integrity,
    }
}

fn private_dir(path: &Path) -> Result<(), SpawnError> {
    let meta = path
        .symlink_metadata()
        .map_err(|_| SpawnError::DataFolder)?;
    let canonical = path.canonicalize().map_err(|_| SpawnError::DataFolder)?;
    if !meta.is_dir()
        || meta.uid() != crate::peer::own_uid()
        || meta.mode() & 0o077 != 0
        || canonical != path
    {
        return Err(SpawnError::DataFolder);
    }
    Ok(())
}

/// Copies the bundled helper of `app_path` into a fresh command directory. The source and the
/// copy must both satisfy the helper's code requirement; a failure removes the directory.
pub fn stage(
    pacer_home: &Path,
    installation_id: &str,
    app_path: &Path,
    code: &dyn CodeIdentity,
) -> Result<Staged, SpawnError> {
    if !crate::validate::identifier(installation_id) || !app_path.is_absolute() {
        return Err(SpawnError::Integrity);
    }
    let mut directory = pacer_home
        .canonicalize()
        .map_err(|_| SpawnError::DataFolder)?;
    let command_id = uuid::Uuid::new_v4().to_string();
    let parts = [
        "desktop-updates",
        "native",
        installation_id,
        "commands",
        command_id.as_str(),
    ];
    let staged_root = parts
        .iter()
        .fold(directory.clone(), |path, part| path.join(part));
    let staged = Staged {
        helper: staged_root.join("pacer-update-helper"),
        directory: staged_root,
    };
    let result = (|| {
        for part in parts {
            directory.push(part);
            match DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(match storage(&error) {
                        SpawnError::Storage => SpawnError::Storage,
                        _ => SpawnError::Integrity,
                    });
                }
            }
            private_dir(&directory)?;
        }
        let source = app_path.join(BUNDLED_HELPER);
        if !code.check_static(&source, Role::Helper) {
            return Err(SpawnError::Integrity);
        }
        copy_private(&source, &staged.helper)?;
        if !code.check_static(&staged.helper, Role::Helper) {
            return Err(SpawnError::Integrity);
        }
        Ok(())
    })();
    if let Err(error) = result {
        staged.remove();
        return Err(error);
    }
    Ok(staged)
}

fn copy_private(source: &Path, target: &Path) -> Result<(), SpawnError> {
    let mut input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(source)
        .map_err(|_| SpawnError::Integrity)?;
    let meta = input.metadata().map_err(|_| SpawnError::Integrity)?;
    if !meta.is_file() || meta.len() > crate::journal::MAX_HELPER_BYTES {
        return Err(SpawnError::Integrity);
    }
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(target)
        .map_err(|e| storage(&e))?;
    let mut limited = (&mut input).take(crate::journal::MAX_HELPER_BYTES + 1);
    let copied = std::io::copy(&mut limited, &mut output).map_err(|e| storage(&e))?;
    if copied > crate::journal::MAX_HELPER_BYTES {
        return Err(SpawnError::Integrity);
    }
    output.sync_all().map_err(|e| storage(&e))
}

/// Where the helper finds the service, written as its first stdin frame.
pub struct Service {
    pub pacer_home: PathBuf,
    /// The user's home, passed as `HOME`.
    pub user_home: PathBuf,
    pub port: u16,
    pub identity: ProcessIdentity,
    /// The canonical executable the helper verifies as the service (`dev.pacer.cli`).
    pub executable: PathBuf,
}

/// The running helper; owns the unreaped child, so its pid cannot be reused while held.
pub struct SpawnedHelper {
    child: Option<Child>,
    staged: Option<Staged>,
    exit: Option<i32>,
    handed_off: bool,
}

/// How long a helper that was never handed off may take to exit on its own (it exits at
/// stdin end of file) before the drop guard kills it.
const DROP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

impl SpawnedHelper {
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }
}

impl HelperProcess for SpawnedHelper {
    fn try_exit(&mut self) -> std::io::Result<Option<i32>> {
        if self.exit.is_some() {
            return Ok(self.exit);
        }
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        if let Some(status) = child.try_wait()? {
            self.exit = Some(status.code().unwrap_or(-1));
            if let Some(staged) = self.staged.take() {
                staged.remove();
            }
        }
        Ok(self.exit)
    }

    fn abort(&mut self) {
        if self.exit.is_none()
            && let Some(child) = self.child.as_mut()
        {
            // The child is ours and unreaped: its pid still names it.
            let _ = child.kill();
            let _ = child.wait();
            self.exit = Some(-1);
        }
        if let Some(staged) = self.staged.take() {
            staged.remove();
        }
    }

    fn handed_off(&mut self) {
        self.handed_off = true;
    }
}

impl Drop for SpawnedHelper {
    /// A helper that may hold an authorisation must finish on its own: a reaper waits for it.
    /// Any other helper gets [`DROP_GRACE`] to exit and is then killed (TS aborts the pipe
    /// whenever the hand-off is still none). Either way the staged copy is removed after.
    fn drop(&mut self) {
        let child = self.child.take();
        let staged = self.staged.take();
        if self.exit.is_some() || child.is_none() {
            if let Some(staged) = staged {
                staged.remove();
            }
            return;
        }
        let keep = self.handed_off;
        std::thread::spawn(move || {
            if let Some(mut child) = child {
                if !keep {
                    let end = std::time::Instant::now() + DROP_GRACE;
                    while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < end {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    // The child is unreaped until `wait` below, so its pid still names it.
                    if matches!(child.try_wait(), Ok(None)) {
                        let _ = child.kill();
                    }
                }
                let _ = child.wait();
            }
            if let Some(staged) = staged {
                staged.remove();
            }
        });
    }
}

/// Starts `helper --ota-pipe` as a direct child, verifies the running process (our child, our
/// uid, executable is `helper`, code requirement of the helper role), then writes the bootstrap.
pub fn spawn(
    helper: &Path,
    staged: Option<Staged>,
    service: &Service,
    identity: HelperIdentity,
    code: &dyn CodeIdentity,
) -> Result<(HelperPipe, ProcessIdentity), SpawnError> {
    let helper = helper.canonicalize().map_err(|_| SpawnError::Integrity)?;
    let bootstrap = Bootstrap::new(
        service
            .pacer_home
            .canonicalize()
            .map_err(|_| SpawnError::DataFolder)?,
        service.port,
        service.identity.clone(),
        service
            .executable
            .canonicalize()
            .map_err(|_| SpawnError::Integrity)?,
    );
    if !bootstrap.valid() {
        return Err(SpawnError::Unavailable);
    }
    let mut child = Command::new(&helper)
        .arg("--ota-pipe")
        .env_clear()
        .env("HOME", &service.user_home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("PACER_HOME", &service.pacer_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|_| SpawnError::Unavailable)?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let mut process = SpawnedHelper {
        child: Some(child),
        staged,
        exit: None,
        handed_off: false,
    };
    let verified = (|| {
        let pid = process.pid().ok_or(SpawnError::Unavailable)?;
        let details = process_details(pid).ok_or(SpawnError::Integrity)?;
        if details.executable != helper
            || details.parent_pid != std::process::id()
            || details.uid != crate::peer::own_uid()
            || !code.check_process(&details, None, Role::Helper)
            || process_details(pid).as_ref() != Some(&details)
        {
            return Err(SpawnError::Integrity);
        }
        Ok(details.identity)
    })();
    let (identity_of_child, mut stdin, stdout) = match (verified, stdin, stdout) {
        (Ok(id), Some(stdin), Some(stdout)) => (id, stdin, stdout),
        (Err(error), ..) => {
            process.abort();
            return Err(error);
        }
        _ => {
            process.abort();
            return Err(SpawnError::Unavailable);
        }
    };
    if frame::write_value(&mut stdin, &bootstrap).is_err() {
        process.abort();
        return Err(SpawnError::Unavailable);
    }
    let pipe = HelperPipe {
        identity,
        input: Box::new(stdin) as Box<dyn Write + Send>,
        output: Box::new(stdout) as Box<dyn Read + Send>,
        process: Box::new(process),
    };
    Ok((pipe, identity_of_child))
}
