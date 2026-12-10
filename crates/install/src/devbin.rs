//! Is this executable a development build? Under a cargo `target/` directory or a git
//! checkout (a worktree has a `.git` file). A development binary never acts on the real
//! install: its CLI verbs run under the real-install guard.
use std::path::Path;

pub fn is_dev_binary(exe: &Path) -> bool {
    let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let names: Vec<_> = canonical.components().collect();
    let in_target = names.windows(2).any(|pair| {
        pair[0].as_os_str() == "target"
            && matches!(pair[1].as_os_str().to_str(), Some("debug" | "release"))
    });
    in_target
        || canonical
            .ancestors()
            .skip(1)
            .any(|dir| dir.join(".git").exists())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn target_and_checkout_paths_are_development_builds() {
        assert!(is_dev_binary(Path::new(
            "/nonexistent/x/target/debug/pacer"
        )));
        assert!(is_dev_binary(Path::new(
            "/nonexistent/x/target/release/pacer"
        )));
        assert!(!is_dev_binary(Path::new("/nonexistent/bin/pacer")));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".git"), "gitdir: x").unwrap();
        assert!(is_dev_binary(&dir.path().join("dist/pacer")));
    }
}
