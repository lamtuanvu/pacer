//! `launch.json` and the run directory's bookkeeping files (R37).
//!
//! `launch.json` holds no secrets: environment *names* only. The values travel
//! in the wrapper's own environment, and keys on fd 3.

use crate::driver::{ProfileRecord, SessionSpec};
use crate::error::{Result, invalid};
use pacer_foundation::fsutil::write_private;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const DEFAULT_JOURNAL_CAP: u64 = 256 * 1024 * 1024;
pub const DEFAULT_STOP_GRACE_MS: u64 = 5_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Launch {
    /// The key into the wrapper's driver registry.
    pub driver: String,
    /// The agent's argv. Never run through a shell (SEC-5).
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Names of the variables the wrapper was started with. Values are not
    /// recorded.
    #[serde(default)]
    pub env_names: BTreeSet<String>,
    pub profile: ProfileRecord,
    pub session: SessionSpec,
    /// The control socket (in the short runtime dir). Filled by `prepare`.
    #[serde(default)]
    pub socket: PathBuf,
    /// The agent's umask as 3 or 4 octal digits; absent keeps the wrapper's.
    #[serde(default)]
    pub umask: Option<String>,
    /// True when the service writes a secrets frame on fd 3.
    #[serde(default)]
    pub secrets: bool,
    /// Overrides the 256 MiB journal cap (tests, and a future config key).
    #[serde(default)]
    pub journal_cap_bytes: Option<u64>,
    #[serde(default)]
    pub stop_grace_ms: Option<u64>,
}

impl Launch {
    pub fn read(dir: &Path) -> Result<Self> {
        let bytes = std::fs::read(dir.join("launch.json"))?;
        let launch: Self = serde_json::from_slice(&bytes)?;
        launch.validate()?;
        Ok(launch)
    }

    pub fn validate(&self) -> Result<()> {
        if self.argv.is_empty() || self.argv.iter().any(|a| a.contains('\0')) {
            return Err(invalid("launch.json: argv must be a non-empty list"));
        }
        // The agent is found by absolute path, never by the wrapper's PATH
        // or working directory (N6).
        if !Path::new(&self.argv[0]).is_absolute() || !self.cwd.is_absolute() {
            return Err(invalid(
                "launch.json: argv[0] and cwd must be absolute paths",
            ));
        }
        if self.argv.len() > 32 || self.argv.iter().any(|a| a.len() > 4096) {
            return Err(invalid("launch.json: argv is limited to 32 x 4096 bytes"));
        }
        if let Some(mask) = &self.umask
            && !(matches!(mask.len(), 3 | 4) && mask.bytes().all(|b| (b'0'..=b'7').contains(&b)))
        {
            return Err(invalid("launch.json: umask must be 3 or 4 octal digits"));
        }
        Ok(())
    }

    pub fn journal_cap(&self) -> u64 {
        self.journal_cap_bytes.unwrap_or(DEFAULT_JOURNAL_CAP)
    }

    pub fn stop_grace_ms(&self) -> u64 {
        self.stop_grace_ms.unwrap_or(DEFAULT_STOP_GRACE_MS)
    }
}

/// Step 2 of the write-ahead order: create the run directory exclusively
/// (0700) and write `launch.json` (0600). The socket path is chosen here, so
/// an over-long path fails the launch before anything spawns.
pub fn prepare(dir: &Path, launch: Launch) -> Result<Launch> {
    prepare_in(dir, launch, &|k| std::env::var(k).ok())
}

/// [`prepare`] choosing the control socket's directory from `env` instead of the process's.
pub fn prepare_in(
    dir: &Path,
    mut launch: Launch,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Launch> {
    launch.validate()?;
    launch.socket = crate::runtime::socket_path_in(dir, env)?;
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    write_private(&dir.join("launch.json"), &serde_json::to_vec(&launch)?)?;
    Ok(launch)
}

/// Files in the run directory that a fresh attempt must not already have.
pub(crate) const FRESH_FILES: [&str; 5] = ["pid", "child", "started", "exit", "protocol.jsonl"];

pub(crate) fn is_fresh(dir: &Path) -> bool {
    FRESH_FILES.iter().all(|f| !dir.join(f).exists())
}

/// Create a bookkeeping file that must not exist (0600).
pub(crate) fn create_new_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// `exit` is the run's receipt: its decimal exit code.
pub fn read_exit(dir: &Path) -> Option<i32> {
    std::fs::read_to_string(dir.join("exit"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub fn read_pid(dir: &Path) -> Option<i32> {
    std::fs::read_to_string(dir.join("pid"))
        .ok()?
        .trim()
        .parse()
        .ok()
}
