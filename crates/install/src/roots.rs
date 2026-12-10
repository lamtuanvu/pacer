//! The resolved install roots: where the CLI pair, the app bundle, the data home and the
//! service registration directories are. Production reads the real environment; tests point
//! `HOME`, `PACER_HOME`, `PACER_INSTALL_DIR` and `PACER_APP_PATH` at temp directories.
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
};

pub const DEFAULT_APP: &str = "/Applications/pacer.app";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallRoots {
    pub home: PathBuf,
    /// `PACER_HOME`, default `<home>/.pacer`.
    pub pacer_home: PathBuf,
    /// `PACER_INSTALL_DIR`, default `<home>/.local/bin`.
    pub bin_dir: PathBuf,
    /// `<bin_dir>/pacer`.
    pub cli: PathBuf,
    /// `<bin_dir>/pacer-core`: a leftover of the paired layout, deleted on first start.
    pub core: PathBuf,
    /// `PACER_APP_PATH`, default `/Applications/pacer.app`.
    pub app: PathBuf,
    /// `<home>/Library/LaunchAgents`.
    pub launch_agents: PathBuf,
    /// `<home>/.config/systemd/user`.
    pub systemd_user: PathBuf,
    /// The one service label this installation registers: the real one, or under the
    /// `test-seams` feature the unique label `PACER_TEST_SERVICE_LABEL` names. Nothing outside
    /// it is ever adopted, booted out or removed.
    pub service_label: String,
}

/// The label of the real service on this platform.
pub fn default_label() -> &'static str {
    if cfg!(target_os = "macos") {
        crate::guard::REAL_SERVICE_LABEL
    } else {
        "pacer-serve"
    }
}

/// Env variable that names the unique test label (`test-seams` builds only).
pub const TEST_SERVICE_LABEL_ENV: &str = "PACER_TEST_SERVICE_LABEL";

fn service_label(env: &HashMap<String, String>) -> String {
    #[cfg(feature = "test-seams")]
    if let Some(label) = env.get(TEST_SERVICE_LABEL_ENV).filter(|v| !v.is_empty()) {
        return label.clone();
    }
    let _ = env;
    default_label().to_owned()
}

#[derive(Debug, PartialEq, Eq)]
pub enum RootsError {
    /// A path variable that is empty is treated as unset; one that is relative is refused.
    NotAbsolute {
        name: &'static str,
        value: String,
    },
    NoHome,
}

impl fmt::Display for RootsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute { name, value } => {
                write!(f, "{name} must be an absolute path, got {value:?}")
            }
            Self::NoHome => f.write_str("cannot find a home directory: set HOME"),
        }
    }
}

impl std::error::Error for RootsError {}

fn absolute(
    env: &HashMap<String, String>,
    name: &'static str,
) -> Result<Option<PathBuf>, RootsError> {
    match env.get(name).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(value) if Path::new(value).is_absolute() => Ok(Some(PathBuf::from(value))),
        Some(value) => Err(RootsError::NotAbsolute {
            name,
            value: value.clone(),
        }),
    }
}

impl InstallRoots {
    /// Resolve from `env` (a snapshot of the process environment).
    pub fn resolve(env: &HashMap<String, String>) -> Result<Self, RootsError> {
        let home = match absolute(env, "HOME")? {
            Some(home) => home,
            None => crate::guard::account_home().map_err(|_| RootsError::NoHome)?,
        };
        let pacer_home = absolute(env, "PACER_HOME")?.unwrap_or_else(|| home.join(".pacer"));
        let bin_dir =
            absolute(env, "PACER_INSTALL_DIR")?.unwrap_or_else(|| home.join(".local/bin"));
        let app = absolute(env, "PACER_APP_PATH")?.unwrap_or_else(|| PathBuf::from(DEFAULT_APP));
        Ok(Self {
            cli: bin_dir.join("pacer"),
            core: bin_dir.join("pacer-core"),
            launch_agents: home.join("Library/LaunchAgents"),
            systemd_user: home.join(".config/systemd/user"),
            service_label: service_label(env),
            home,
            pacer_home,
            bin_dir,
            app,
        })
    }

    /// The CLI inside the app bundle: `Contents/Resources/pacer`. `Contents/MacOS/pacer` is the
    /// desktop executable and never a CLI (ADR 0021).
    pub fn app_cli(&self) -> PathBuf {
        self.app.join("Contents/Resources/pacer")
    }

    pub fn plist(&self, label: &str) -> PathBuf {
        self.launch_agents.join(format!("{label}.plist"))
    }

    pub fn unit(&self, name: &str) -> PathBuf {
        self.systemd_user.join(name)
    }

    pub fn owner_file(&self) -> PathBuf {
        self.pacer_home.join("owner.json")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.pacer_home.join("logs")
    }
}

#[cfg(test)]
mod tests;
