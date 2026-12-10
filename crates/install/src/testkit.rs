//! Shared fixtures for unit tests: a temp account with its own roots, a guard that protects a
//! fake "real install" elsewhere in the same temp directory, and a desktop app bundle.
#![allow(clippy::unwrap_used)]
use crate::{
    guard::{Guard, RealInstall},
    roots::InstallRoots,
};
use std::{collections::HashMap, fs, os::unix::fs::PermissionsExt, path::Path};

pub struct World {
    pub dir: tempfile::TempDir,
    pub roots: InstallRoots,
    pub guard: Guard,
    pub env: HashMap<String, String>,
}

pub fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    for sub in ["home", "app", "account"] {
        fs::create_dir_all(base.join(sub)).unwrap();
    }
    let env = HashMap::from([
        ("HOME".to_owned(), base.join("home").display().to_string()),
        (
            "PACER_APP_PATH".to_owned(),
            base.join("app/pacer.app").display().to_string(),
        ),
    ]);
    let mut roots = InstallRoots::resolve(&env).unwrap();
    roots.service_label = if cfg!(target_os = "macos") {
        "com.pacer.test.kit"
    } else {
        "pacer-test-kit"
    }
    .into();
    fs::create_dir_all(&roots.bin_dir).unwrap();
    fs::create_dir_all(&roots.pacer_home).unwrap();
    let guard = Guard::new(RealInstall::at(&base.join("account")), false);
    World {
        dir,
        roots,
        guard,
        env,
    }
}

pub fn script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl World {
    /// The fixture bundle: `Contents/Resources/pacer` (the CLI) and `Contents/MacOS/pacer`.
    pub fn app(&self) {
        script(&self.roots.app_cli(), "#!/bin/sh\necho 'pacer app'\n");
        script(&self.roots.app.join("Contents/MacOS/pacer"), "#!/bin/sh\n");
    }

    /// The desktop's takeover: the command link points into the bundle.
    pub fn app_link(&self) {
        std::os::unix::fs::symlink(self.roots.app_cli(), &self.roots.cli).unwrap();
    }

    pub fn backup(&self, stamp: &str, version: &str) -> std::path::PathBuf {
        let path = self.roots.bin_dir.join(format!("pacer.pre-app-{stamp}"));
        script(&path, &format!("#!/bin/sh\necho 'pacer {version}'\n"));
        path
    }
}
