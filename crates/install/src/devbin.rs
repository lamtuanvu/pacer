//! Is this executable a development build, one that must never become, or act as, the
//! installed service?
//!
//! A development build lives in a cargo target directory (found by cargo's own markers, not
//! only by its name), in a git worktree (a `.git` *file*), in a source checkout below the
//! account's home (a `.git` directory), or under an Orca workspace or a `.worktrees` folder.
//! The walk never looks at `.git` in the account home or above it: a dotfiles repository in
//! `~`, or Homebrew's own checkout in `/opt/homebrew`, does not make an installed binary a
//! development build.
use std::path::{Path, PathBuf};

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Cargo's own marks: a profile directory (`debug`, `release`, a custom profile, with or
/// without a target triple in front) holds `.fingerprint`, or `deps` next to `build`; a target
/// directory holds `.rustc_info.json`. Failing those, `<target>/{debug,release}` where
/// `<target>` is named `target` or carries `CACHEDIR.TAG`.
fn in_cargo_target(path: &Path) -> bool {
    path.ancestors().skip(1).any(|dir| {
        if dir.join(".fingerprint").is_dir()
            || (dir.join("deps").is_dir() && dir.join("build").is_dir())
            || dir.join(".rustc_info.json").is_file()
        {
            return true;
        }
        let is_profile = matches!(
            dir.file_name().and_then(|n| n.to_str()),
            Some("debug" | "release")
        );
        let Some(target) = dir.parent().filter(|_| is_profile) else {
            return false;
        };
        target.file_name().is_some_and(|n| n == "target") || target.join("CACHEDIR.TAG").is_file()
    })
}

/// `exe` is a development build, judged relative to the account home `home`.
pub fn is_dev_binary(exe: &Path, home: &Path) -> bool {
    let exe = canonical(exe);
    let home = canonical(home);
    if in_cargo_target(&exe) {
        return true;
    }
    if exe.starts_with(home.join("orca/workspaces"))
        || exe.components().any(|c| c.as_os_str() == ".worktrees")
    {
        return true;
    }
    exe.ancestors()
        .skip(1)
        .any(|dir| match std::fs::symlink_metadata(dir.join(".git")) {
            // A worktree or submodule: a `.git` file, wherever it is.
            Ok(meta) if meta.is_file() => true,
            // A checkout: a `.git` directory, only strictly below the account home.
            Ok(meta) if meta.is_dir() => dir != home && dir.starts_with(&home),
            _ => false,
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn target_dirs_are_development_builds_by_name_or_by_cargo_marker() {
        let home = Path::new("/nonexistent/home");
        assert!(is_dev_binary(
            Path::new("/nonexistent/x/target/debug/pacer"),
            home
        ));
        assert!(is_dev_binary(
            Path::new("/nonexistent/x/target/release/pacer"),
            home
        ));
        assert!(!is_dev_binary(Path::new("/nonexistent/bin/pacer"), home));
        // A target dir with another name, as CARGO_TARGET_DIR makes (the incident of S4.2).
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let debug = base.join("pacer-cargo-target/s4/debug");
        fs::create_dir_all(&debug).unwrap();
        assert!(!is_dev_binary(&debug.join("pacer"), &base));
        fs::write(base.join("pacer-cargo-target/s4/CACHEDIR.TAG"), "x").unwrap();
        assert!(is_dev_binary(&debug.join("pacer"), &base));
    }

    #[test]
    fn cargo_marks_find_triple_and_custom_profile_directories() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        // A target triple in front of the profile, and a custom profile name.
        let triple = base.join("out/aarch64-apple-darwin/release");
        fs::create_dir_all(triple.join(".fingerprint")).unwrap();
        assert!(is_dev_binary(&triple.join("pacer"), &home));
        let custom = base.join("out2/dist-profile");
        fs::create_dir_all(custom.join("deps")).unwrap();
        fs::create_dir_all(custom.join("build")).unwrap();
        assert!(is_dev_binary(&custom.join("pacer"), &home));
        // `.rustc_info.json` at the target root covers whatever is below it.
        let root = base.join("out3");
        fs::create_dir_all(root.join("x86_64-unknown-linux-gnu/odd")).unwrap();
        fs::write(root.join(".rustc_info.json"), "{}").unwrap();
        assert!(is_dev_binary(
            &root.join("x86_64-unknown-linux-gnu/odd/pacer"),
            &home
        ));
        // A plain install directory has none of these.
        fs::create_dir_all(base.join("opt/pacer/release")).unwrap();
        assert!(!is_dev_binary(&base.join("opt/pacer/release/pacer"), &home));
    }

    #[test]
    fn a_git_file_marks_a_worktree_anywhere_and_a_git_dir_only_below_the_home() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        // Dotfiles: a repository in the home itself does not make ~/.local/bin/pacer a dev build.
        fs::create_dir_all(home.join(".git")).unwrap();
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        assert!(!is_dev_binary(&home.join(".local/bin/pacer"), &home));
        // A checkout below the home does.
        fs::create_dir_all(home.join("src/pacer/.git")).unwrap();
        assert!(is_dev_binary(&home.join("src/pacer/dist/pacer"), &home));
        // A worktree is a `.git` file, even outside the home.
        let tree = base.join("elsewhere/tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join(".git"), "gitdir: x").unwrap();
        assert!(is_dev_binary(&tree.join("dist/pacer"), &home));
        // A `.git` directory above the home (Homebrew's own checkout) does not.
        let brew = base.join("opt/homebrew");
        fs::create_dir_all(brew.join(".git")).unwrap();
        fs::create_dir_all(brew.join("Cellar/pacer/1/bin")).unwrap();
        assert!(!is_dev_binary(
            &brew.join("Cellar/pacer/1/bin/pacer"),
            &home
        ));
    }

    #[test]
    fn orca_workspaces_and_worktrees_folders_are_development_builds() {
        let home = Path::new("/nonexistent/home");
        assert!(is_dev_binary(
            &home.join("orca/workspaces/pacer/x/dist/pacer"),
            home
        ));
        assert!(is_dev_binary(
            Path::new("/nonexistent/p/.worktrees/a/pacer"),
            home
        ));
    }
}
