//! Atomic replacement of a single executable. Every write and smoke launch is guarded.
use pacer_foundation::Ctx;
use pacer_install::guard::{Guard, RealInstall};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Always protected, including private helper entry points; an environment variable cannot
/// turn this guard off. Check before canonicalization or any open of the requested target.
pub fn guard_target(target: &Path) -> Result<Guard, String> {
    let guard = Guard::new(RealInstall::of_account().map_err(|e| e.to_string())?, false);
    guard
        .check_path(target, "replace binary")
        .map_err(|e| e.to_string())?;
    if let Ok(exe) = std::env::current_exe() {
        let home = pacer_install::guard::account_home().map_err(|e| e.to_string())?;
        refuse_source_self_replacement(target, &exe, &home)?;
        if let Some(home) = std::env::var_os("HOME") {
            refuse_source_self_replacement(target, &exe, Path::new(&home))?;
        }
    }
    Ok(guard)
}

/// Development identity belongs to the running executable; a separate install copy is allowed.
pub(crate) fn refuse_source_self_replacement(
    target: &Path,
    exe: &Path,
    home: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let same_file = match (fs::metadata(target), fs::metadata(exe)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    };
    if same_file && pacer_install::devbin::is_dev_binary(exe, home) {
        return Err(
            "refusing to replace the running updater executable; use a separate install copy"
                .into(),
        );
    }
    Ok(())
}

/// Bounded process output goes into private files, avoiding pipe deadlocks and unbounded RAM.
pub(crate) fn command_output(
    ctx: &Ctx,
    exe: &Path,
    args: &[&str],
    seconds: u64,
    dir: &Path,
) -> Result<(bool, String), String> {
    let log = tempfile::tempfile_in(dir).map_err(|e| e.to_string())?;
    let err = tempfile::tempfile_in(dir).map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .args(args)
        .env_clear()
        .envs(&ctx.env)
        .env("HOME", &ctx.home)
        .env("PACER_HOME", &ctx.pacer_home)
        .env("PACER_LOGIN_ENV", "off")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(err)
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let end = Instant::now() + Duration::from_secs(seconds);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(child.id() as i32),
                    nix::sys::signal::Signal::SIGKILL,
                );
                let _ = child.wait();
                return Err("timed out".into());
            }
        }
    };
    use std::io::{Read, Seek};
    let mut log = log;
    log.rewind().map_err(|e| e.to_string())?;
    let mut out = String::new();
    log.take(65536)
        .read_to_string(&mut out)
        .map_err(|e| e.to_string())?;
    Ok((status.success(), out))
}

pub(crate) fn command(
    ctx: &Ctx,
    exe: &Path,
    args: &[&str],
    seconds: u64,
    dir: &Path,
) -> Result<String, String> {
    match command_output(ctx, exe, args, seconds, dir)? {
        (true, out) => Ok(out),
        (false, _) => Err("process exited unsuccessfully".into()),
    }
}

pub fn replace(
    ctx: &Ctx,
    target: &Path,
    bytes: &[u8],
    version: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let guard = guard_target(target)?;
    let real = target
        .canonicalize()
        .map_err(|_| format!("cannot find the running binary at {}", target.display()))?;
    let dir = real.parent().ok_or("binary has no parent")?;
    let name = real
        .file_name()
        .ok_or("binary has no name")?
        .to_string_lossy();
    let tmp = dir.join(format!(".{name}.update-{}", std::process::id()));
    let backup = PathBuf::from(format!("{}.bak", real.display()));
    let backup_tmp = dir.join(format!(".{name}.bak.update-{}", std::process::id()));
    for p in [&real, &tmp, &backup, &backup_tmp] {
        guard
            .check_path(p, "stage update")
            .map_err(|e| e.to_string())?;
    }
    // Never truncate a stale stage or follow a stage/backup symlink.
    let mut stage_owned = false;
    let mut backup_owned = false;
    let result = (|| -> Result<(), String> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        stage_owned = true;
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(|e| e.to_string())?;
        // Linux refuses exec while any writable descriptor of this inode remains open.
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        // D3: do not re-sign a signed release or consult the user's Keychain.
        // New files created by write(2) do not inherit com.apple.quarantine from the feed.
        let out = command(ctx, &tmp, &["--version"], 15, dir).unwrap_or_default();
        if !out.split_whitespace().any(|word| word == version) {
            return Err(format!(
                "the downloaded binary did not report version {version} when run (output: {}); nothing was changed",
                if out.trim().is_empty() {
                    "none".into()
                } else {
                    out.trim().chars().take(200).collect::<String>()
                }
            ));
        }
        #[cfg(feature = "test-seams")]
        if ctx
            .env
            .get("PACER_TEST_UPDATE_STOP_AFTER_STAGE")
            .is_some_and(|v| v == "1")
            && fs::remove_file(ctx.pacer_home.join(".test-update-stop-after-stage")).is_ok()
        {
            fs::write(dir.join("staged"), "ready").map_err(|e| e.to_string())?;
            while !dir.join("continue-update").exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if let Err(e) = fs::hard_link(&real, &backup_tmp) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(e.to_string());
            }
            let mut dest = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o755)
                .open(&backup_tmp)
                .map_err(|e| e.to_string())?;
            backup_owned = true;
            std::io::copy(
                &mut fs::File::open(&real).map_err(|e| e.to_string())?,
                &mut dest,
            )
            .and_then(|_| dest.sync_all())
            .map_err(|e| e.to_string())?;
        } else {
            backup_owned = true;
        }
        fs::rename(&backup_tmp, &backup).map_err(|e| e.to_string())?;
        backup_owned = false;
        fs::rename(&tmp, &real).map_err(|e| e.to_string())?;
        stage_owned = false;
        let _ = fs::File::open(dir).and_then(|f| f.sync_all());
        Ok(())
    })();
    if stage_owned {
        let _ = fs::remove_file(&tmp);
    }
    if backup_owned {
        let _ = fs::remove_file(&backup_tmp);
    }
    result.map(|()| (real, backup))
}
