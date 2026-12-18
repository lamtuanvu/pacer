//! Shared Rust build output for task executors (`src/exec/build-cache.ts`, #1538).
//!
//! Each task builds in its own worktree. A shared `CARGO_TARGET_DIR` (or `build.build-dir`) across
//! worktrees of one repository is unsafe: cargo gives a workspace crate the same artifact name in
//! every checkout and decides freshness from file modification times, so a checkout whose sources
//! are older than another task's build links that task's code without rebuilding. sccache keys its
//! cache on file contents instead, so pacer points cargo at it (`RUSTC_WRAPPER`) when it is
//! installed: a new task reuses dependencies another task compiled, and parallel tasks share the
//! cache safely through the sccache server. Workspace crates built incrementally are not cached and
//! stay in the worktree's own `target/`, which pacer deletes when the task settles.
use crate::login_env::Env;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Variables a user may already set to choose a compiler wrapper; pacer never overrides them.
const WRAPPER_KEYS: [&str; 2] = ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"];

/// A regular file the current user may execute (`accessSync(path, X_OK)`).
fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file())
        && nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_ok()
}

/// `buildCacheConfigured`: `execution.build_cache` from the active strategy. A missing or invalid
/// strategy keeps the default (on).
pub fn build_cache_configured(home: &Path) -> bool {
    pacer_config::strategy::load_strategy(home)
        .map(|strategy| {
            strategy.pointer("/execution/build_cache") != Some(&serde_json::Value::Bool(false))
        })
        .unwrap_or(true)
}

/// The first executable `bin` in `path` (a `PATH` value; relative entries are skipped), or `None`.
pub fn find_on_path(bin: &str, path: Option<&str>) -> Option<PathBuf> {
    path.unwrap_or("")
        .split(':')
        .filter(|dir| dir.starts_with('/'))
        .map(|dir| Path::new(dir).join(bin))
        .find(|candidate| executable(candidate))
}

fn sets_wrapper(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        let key = line.strip_prefix("build.").unwrap_or(line);
        key.strip_prefix("rustc-wrapper")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })
}

/// True when a cargo configuration file cargo would read for `repo` (the repository folder and its
/// parents, then `CARGO_HOME`) sets `rustc-wrapper`. An injected `RUSTC_WRAPPER` would override it,
/// so pacer leaves it alone.
pub fn cargo_config_sets_wrapper(env: &Env, repo: Option<&str>) -> bool {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut dir = repo.filter(|r| r.starts_with('/')).map(PathBuf::from);
    while let Some(current) = dir {
        dirs.push(current.join(".cargo"));
        dir = current.parent().map(Path::to_path_buf);
    }
    let cargo_home = env
        .get("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env.get("HOME").map(|home| Path::new(home).join(".cargo")));
    dirs.extend(cargo_home);
    dirs.iter().any(|dir| {
        ["config.toml", "config"]
            .iter()
            .any(|name| fs::read_to_string(dir.join(name)).is_ok_and(|text| sets_wrapper(&text)))
    })
}

/// Variables to add to an executor environment so cargo reuses compiled dependencies across tasks.
/// Empty when the setting is off, the environment or a cargo configuration file already names a
/// compiler wrapper, or sccache is not on the executor's `PATH`.
pub fn build_cache_env(env: &Env, enabled: bool, repo: Option<&str>) -> Env {
    let mut added = Env::new();
    if !enabled
        || WRAPPER_KEYS.iter().any(|key| env.contains_key(*key))
        || cargo_config_sets_wrapper(env, repo)
    {
        return added;
    }
    if let Some(sccache) = find_on_path("sccache", env.get("PATH").map(String::as_str)) {
        added.insert(
            "RUSTC_WRAPPER".into(),
            sccache.to_string_lossy().into_owned(),
        );
    }
    added
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn sccache_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("sccache");
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        (dir, path)
    }

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn sccache_on_path_becomes_the_wrapper() {
        let (dir, path) = sccache_dir();
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().to_string_lossy().into_owned();
        let added = build_cache_env(&env(&[("PATH", &path), ("HOME", &home_path)]), true, None);
        assert_eq!(
            added.get("RUSTC_WRAPPER").map(String::as_str),
            Some(format!("{}/sccache", dir.path().display()).as_str())
        );
    }

    #[test]
    fn nothing_is_added_when_off_missing_or_already_chosen() {
        let (_dir, path) = sccache_dir();
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().to_string_lossy().into_owned();
        let base = [("PATH", path.as_str()), ("HOME", home_path.as_str())];
        assert!(build_cache_env(&env(&base), false, None).is_empty());
        assert!(
            build_cache_env(
                &env(&[("PATH", "/nonexistent"), ("HOME", &home_path)]),
                true,
                None
            )
            .is_empty()
        );
        for key in ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"] {
            let mut chosen = env(&base);
            chosen.insert(key.into(), "other".into());
            assert!(build_cache_env(&chosen, true, None).is_empty(), "{key}");
        }
    }

    #[test]
    fn a_cargo_config_wrapper_is_left_alone() {
        let (_dir, path) = sccache_dir();
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let repo_path = repo.path().to_string_lossy().into_owned();
        let home_path = home.path().to_string_lossy().into_owned();
        let vars = env(&[("PATH", &path), ("HOME", &home_path)]);
        assert!(!build_cache_env(&vars, true, Some(&repo_path)).is_empty());
        fs::create_dir_all(repo.path().join(".cargo")).unwrap();
        fs::write(
            repo.path().join(".cargo/config.toml"),
            "[build]\nrustc-wrapper = \"x\"\n",
        )
        .unwrap();
        assert!(build_cache_env(&vars, true, Some(&repo_path)).is_empty());
        fs::write(
            repo.path().join(".cargo/config.toml"),
            "# rustc-wrapper = \"x\"\n",
        )
        .unwrap();
        assert!(!build_cache_env(&vars, true, Some(&repo_path)).is_empty());
        fs::create_dir_all(home.path().join(".cargo")).unwrap();
        fs::write(
            home.path().join(".cargo/config"),
            "build.rustc-wrapper='y'\n",
        )
        .unwrap();
        assert!(build_cache_env(&vars, true, Some(&repo_path)).is_empty());
    }
}
