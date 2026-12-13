//! The installation owner record (ADR 0021): `$PACER_HOME/owner.json`.
//!
//! The file is shared with the desktop app (`desktop/src-tauri/src/owner.rs`), which reads and
//! writes the same JSON: `{schema: 1, owner, executable, at}`, `at` whole unix seconds (a JSON
//! integer, because the desktop declares it `u64`), mode 0600, replaced atomically. A missing or
//! malformed record means "no recorded owner". Every write goes through the [`Guard`].
use crate::{atomic, guard::Guard, roots::InstallRoots};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

/// What a CLI that is not the owner says when the desktop owns the installation.
pub const MANAGED_BY_DESKTOP_MESSAGE: &str = "pacer is managed by the pacer app; update or change the service from the app (Settings), or run with --release-ownership to hand it back to this CLI";

/// The release identifier of the desktop bundle; a fixture build uses its own.
pub const DESKTOP_IDENTIFIER: &str = "dev.pacer.desktop";

const MAX_RECORD_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Cli,
    Desktop,
}

impl Owner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Desktop => "desktop",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerRecord {
    pub owner: Owner,
    pub executable: String,
    pub at: u64,
}

/// The record as bytes, in the key order and layout the TypeScript writer uses.
pub fn render(owner: Owner, executable: &str, at: u64) -> String {
    let executable = serde_json::Value::String(executable.to_owned());
    format!(
        "{{\n  \"schema\": 1,\n  \"owner\": \"{}\",\n  \"executable\": {executable},\n  \"at\": {at}\n}}\n",
        owner.as_str()
    )
}

/// Parse a record; anything the desktop's reader would refuse is "no record" here too.
pub fn parse(bytes: &[u8]) -> Option<OwnerRecord> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object()?;
    if object.get("schema")?.as_u64()? != 1 {
        return None;
    }
    let owner = match object.get("owner")?.as_str()? {
        "cli" => Owner::Cli,
        "desktop" => Owner::Desktop,
        _ => return None,
    };
    let executable = object.get("executable")?.as_str()?;
    if !Path::new(executable).is_absolute() {
        return None;
    }
    Some(OwnerRecord {
        owner,
        executable: executable.to_owned(),
        at: whole_seconds(object.get("at")?)?,
    })
}

/// `at` as whole seconds. The TypeScript writer once wrote a fractional number; read it as its
/// floor, as the TypeScript reader did.
fn whole_seconds(value: &serde_json::Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0 && *f < 1.8e19)
            .map(|f| f.floor() as u64)
    })
}

pub fn read_owner(roots: &InstallRoots) -> Option<OwnerRecord> {
    let path = roots.owner_file();
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_RECORD_BYTES {
        return None;
    }
    parse(&fs::read(&path).ok()?)
}

/// Atomic, mode 0600; creates `$PACER_HOME` (0700) when it is missing.
pub fn write_owner(
    guard: &Guard,
    roots: &InstallRoots,
    owner: Owner,
    executable: &str,
    at: u64,
) -> io::Result<()> {
    atomic::ensure_dir(guard, &roots.pacer_home, 0o700)?;
    atomic::write_atomic(
        guard,
        &roots.owner_file(),
        render(owner, executable, at).as_bytes(),
        0o600,
    )
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// True when `path` resolves into some `*.app/Contents/...` bundle.
pub fn is_inside_app_bundle(path: &Path) -> bool {
    canonical(path).to_string_lossy().contains(".app/Contents/")
}

/// The CLI becomes the owner only when it installs the service, and only when nothing else
/// claimed the installation: an absent record, or one that already says `cli`. A desktop record
/// is never overwritten (use `--release-ownership`). An executable inside a `.app` bundle never
/// becomes a `cli` owner. Returns whether the record was written.
pub fn claim_cli_ownership(
    guard: &Guard,
    roots: &InstallRoots,
    executable: &Path,
    at: u64,
) -> io::Result<bool> {
    if is_inside_app_bundle(executable) {
        return Ok(false);
    }
    if read_owner(roots).is_some_and(|current| current.owner != Owner::Cli) {
        return Ok(false);
    }
    write_owner(guard, roots, Owner::Cli, &executable.to_string_lossy(), at)?;
    Ok(true)
}

/// The desktop's own bundled CLI must run its own commands without tripping the deference: the
/// CLI this process resolves to (`PACER_BIN`, then the running executable) is the recorded
/// executable, or it runs from the recorded executable's directory. This prevents accidental
/// cross-owner changes; it is not an authorization boundary, since anyone can set `PACER_BIN`.
pub fn is_recorded_owner_executable(
    record: &OwnerRecord,
    env: &HashMap<String, String>,
    current_exe: &Path,
) -> bool {
    let recorded = canonical(Path::new(&record.executable));
    let named = env
        .get("PACER_BIN")
        .filter(|v| Path::new(v).is_absolute())
        .map_or_else(|| current_exe.to_path_buf(), PathBuf::from);
    canonical(&named) == recorded
        || canonical(current_exe).parent().is_some_and(|dir| {
            recorded
                .parent()
                .is_some_and(|recorded_dir| dir == recorded_dir)
        })
}

/// `None` when this command may proceed: no desktop owner is recorded, or this process is the
/// desktop's own bundled CLI. Otherwise the refusal text (exit 2).
pub fn owner_refusal(
    roots: &InstallRoots,
    command: &str,
    env: &HashMap<String, String>,
    current_exe: &Path,
) -> Option<String> {
    let record = read_owner(roots)?;
    (record.owner == Owner::Desktop && !is_recorded_owner_executable(&record, env, current_exe))
        .then(|| format!("pacer {command}: {MANAGED_BY_DESKTOP_MESSAGE}"))
}

/// The desktop's per-OS config directory for its bundle identifier.
pub fn desktop_config_dir(
    roots: &InstallRoots,
    env: &HashMap<String, String>,
    identifier: &str,
) -> PathBuf {
    if cfg!(target_os = "macos") {
        roots
            .home
            .join("Library/Application Support")
            .join(identifier)
    } else {
        env.get("XDG_CONFIG_HOME")
            .filter(|v| Path::new(v).is_absolute())
            .map_or_else(|| roots.home.join(".config"), PathBuf::from)
            .join(identifier)
    }
}

/// An existing desktop install that consented before the owner record existed has none (issue
/// 680). With no `owner.json`, a desktop consent file that is not "keep mine", and the app's
/// bundled CLI present, write the desktop owner once. Returns whether it wrote.
pub fn migrate_consented_desktop(
    guard: &Guard,
    roots: &InstallRoots,
    env: &HashMap<String, String>,
    identifier: &str,
    at: u64,
) -> io::Result<bool> {
    if fs::symlink_metadata(roots.owner_file()).is_ok() {
        return Ok(false);
    }
    let consent = desktop_config_dir(roots, env, identifier).join("consent.json");
    let Ok(bytes) = fs::read(&consent) else {
        return Ok(false);
    };
    let keep = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .is_some_and(|value| value["keep"] == true);
    let cli = roots.app_cli();
    if keep || !cli.is_file() {
        return Ok(false);
    }
    write_owner(guard, roots, Owner::Desktop, &cli.to_string_lossy(), at)?;
    Ok(true)
}

#[cfg(test)]
mod tests;
