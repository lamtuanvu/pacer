//! The real-install guard (AGENTS.md "Never touch the user's real pacer install";
//! `scripts/lib/real-install-guard.ts` is the TypeScript twin).
//!
//! The harness only ever runs binaries from this workspace's cargo target directory or
//! source tree. A binary override that resolves into the maintainer's installed pacer is
//! refused unless `PACER_ALLOW_REAL_INSTALL=1`, which only the maintainer sets.
use std::path::{Path, PathBuf};

/// Paths that belong to the real installation, for a given real `home`.
pub(crate) fn real_install_roots(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications/pacer.app"),
        home.join(".local/bin"),
        home.join(".pacer"),
        home.join("Library/LaunchAgents/com.pacer.serve.plist"),
    ]
}

fn fold(path: &Path) -> String {
    // APFS is case-insensitive by default: `/Applications/Pacer.app` is the same bundle.
    path.to_string_lossy().to_lowercase()
}

fn under(path: &Path, root: &Path) -> bool {
    let (path, root) = (fold(path), fold(root));
    path == root || path.starts_with(&format!("{root}/"))
}

/// Canonicalises `path` (following symlinks) and checks it against the real install and the allowed roots.
pub(crate) fn check_binary(
    path: &Path,
    home: &Path,
    allowed_roots: &[PathBuf],
    allow_real: bool,
) -> Result<PathBuf, String> {
    if allow_real {
        return Ok(path.to_path_buf());
    }
    let real = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    // The real roots are canonicalised too, so a symlinked home cannot hide them.
    for root in real_install_roots(home) {
        let root = root.canonicalize().unwrap_or(root);
        if under(&real, &root) {
            return Err(format!(
                "{} resolves into the real pacer install ({}); set PACER_ALLOW_REAL_INSTALL=1 only if the maintainer asked",
                path.display(),
                root.display()
            ));
        }
    }
    let inside = allowed_roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| under(&real, &root));
    if inside {
        Ok(real)
    } else {
        Err(format!(
            "{} is outside the cargo target directory and the workspace",
            real.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path().join("home");
        let target = dir.path().join("target");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&target).unwrap_or_else(|e| panic!("{e}"));
        (dir, home, target)
    }

    #[test]
    fn a_binary_in_the_target_directory_passes() {
        let (_dir, home, target) = tree();
        let bin = target.join("pacer");
        std::fs::write(&bin, "").unwrap_or_else(|e| panic!("{e}"));
        assert!(check_binary(&bin, &home, std::slice::from_ref(&target), false).is_ok());
    }

    #[test]
    fn the_local_bin_pacer_is_refused_even_through_a_symlink() {
        let (_dir, home, target) = tree();
        let real = home.join(".local/bin/pacer");
        std::fs::write(&real, "").unwrap_or_else(|e| panic!("{e}"));
        let error = check_binary(&real, &home, std::slice::from_ref(&target), false);
        assert!(error.is_err_and(|e| e.contains("real pacer install")));
        // A link inside the target directory that points at the install does not hide it.
        let link = target.join("pacer");
        std::os::unix::fs::symlink(&real, &link).unwrap_or_else(|e| panic!("{e}"));
        let error = check_binary(&link, &home, std::slice::from_ref(&target), false);
        assert!(error.is_err_and(|e| e.contains("real pacer install")));
    }

    #[test]
    fn a_path_outside_the_target_and_workspace_is_refused() {
        let (dir, home, target) = tree();
        let stray = dir.path().join("elsewhere");
        std::fs::write(&stray, "").unwrap_or_else(|e| panic!("{e}"));
        let error = check_binary(&stray, &home, std::slice::from_ref(&target), false);
        assert!(error.is_err_and(|e| e.contains("outside")));
    }

    #[test]
    fn the_escape_hatch_allows_the_install() {
        let (_dir, home, target) = tree();
        let real = home.join(".local/bin/pacer");
        std::fs::write(&real, "").unwrap_or_else(|e| panic!("{e}"));
        assert!(check_binary(&real, &home, &[target], true).is_ok());
    }

    #[test]
    fn the_application_bundle_is_refused_in_any_case() {
        let home = PathBuf::from("/nonexistent-home");
        let roots = real_install_roots(&home);
        assert!(under(
            Path::new("/Applications/Pacer.app/Contents/Resources/pacer"),
            &roots[0]
        ));
        let error = check_binary(
            Path::new("/Applications/pacer.app/Contents/Resources/pacer"),
            &home,
            &[],
            false,
        );
        // Either the bundle is absent on this machine (cannot resolve) or it is refused.
        assert!(error.is_err());
    }
}
