//! Native behaviour for the registries that used to forward to the TypeScript reader
//! (maintainer decisions Q1/Q3/Q4 in the M3 residual decision record). Every input below
//! is answered by `pacer-repos`; none of them needs Core.
#![allow(clippy::unwrap_used)]
use pacer_foundation::{Ctx, api::Code};
use pacer_repos::{list_repos, list_repos_read_only, remove_repo, repo_for};
use std::{fs, path::Path};

const NOW: f64 = 1_700_000_000.0;

fn home(repos: Option<&str>, aliases: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("state")).unwrap();
    if let Some(repos) = repos {
        fs::write(dir.path().join("state/repos.json"), repos).unwrap();
    }
    if let Some(aliases) = aliases {
        fs::write(dir.path().join("state/repo-paths.json"), aliases).unwrap();
    }
    dir
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::with(dir.into(), dir.into(), Default::default(), NOW)
}

fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join("state").join(name)).unwrap()
}

#[test]
fn bad_entries_are_skipped_by_listing_and_kept_on_rewrite() {
    const REG: &str = concat!(
        r#"{"/a":{"key":"github.com/acme/a","path":"/a","lastUsed":3},"#,
        r#""/null":null,"#,
        r#""/string":"x","#,
        r#""/number":5,"#,
        r#""/no-key":{"path":"/no-key","lastUsed":1},"#,
        r#""/bad-key":{"key":5,"path":"/bad-key","lastUsed":1},"#,
        r#""/relative":{"key":"k","path":"relative","lastUsed":1}}"#
    );
    let dir = home(Some(REG), None);
    let keys: Vec<_> = list_repos_read_only(dir.path())
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(keys, ["github.com/acme/a"]);
    remove_repo(&ctx(dir.path()), "absent").unwrap();
    // The rewrite is the JavaScript object spread: skipped entries stay byte-identical.
    assert_eq!(read(dir.path(), "repos.json"), REG);
}

#[test]
fn throwing_and_nan_last_used_sort_after_finite_values_in_file_order() {
    const REG: &str = concat!(
        r#"{"/slow":{"key":"slow","path":"/slow","lastUsed":1},"#,
        r#""/throws":{"key":"throws","path":"/throws","lastUsed":{"toString":1}},"#,
        r#""/nan":{"key":"nan","path":"/nan","lastUsed":"x"},"#,
        r#""/fast":{"key":"fast","path":"/fast","lastUsed":2},"#,
        r#""/missing":{"key":"missing","path":"/missing"},"#,
        r#""/tail":{"key":"tail","path":"/tail","lastUsed":"y"}}"#
    );
    let dir = home(Some(REG), None);
    let keys: Vec<_> = list_repos_read_only(dir.path())
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(keys, ["fast", "slow", "throws", "nan", "missing", "tail"]);
}

#[test]
fn relative_aliases_are_absent_and_prototype_names_are_own_keys() {
    const REG: &str = r#"{"/a":{"key":"github.com/acme/a","path":"/a","lastUsed":1},"constructor":{"key":"github.com/acme/c","path":"/c","lastUsed":2}}"#;
    let dir = home(
        Some(REG),
        Some(r#"{"/rel":"r/a","/proto":"constructor","/abs":"/a"}"#),
    );
    // A relative alias is ignored, so lookup falls back to the root name.
    let rel = repo_for(dir.path(), "/rel");
    assert_eq!(rel["key"].as_str().unwrap().starts_with("local:"), true);
    // A prototype key is just an own registry key, not an inherited property.
    assert_eq!(repo_for(dir.path(), "/proto")["key"], "github.com/acme/c");
    assert_eq!(repo_for(dir.path(), "/abs")["key"], "github.com/acme/a");
}

#[test]
fn lone_surrogates_survive_a_rewrite_as_utf16_units() {
    const REG: &str = r#"{"/a":{"key":"k\u0000\ud800","path":"/a","lastUsed":1}}"#;
    let dir = home(Some(REG), None);
    assert_eq!(list_repos_read_only(dir.path()).len(), 1);
    remove_repo(&ctx(dir.path()), "absent").unwrap();
    assert_eq!(read(dir.path(), "repos.json"), REG);
}

fn deep(levels: usize) -> String {
    format!(
        r#"{{"/a":{{"key":"k","path":"/a","lastUsed":1,"d":{}{}}}}}"#,
        "[".repeat(levels),
        "]".repeat(levels)
    )
}

#[test]
fn nesting_past_the_limit_reads_empty_and_is_never_pruned() {
    let text = deep(129);
    let dir = home(Some(&text), None);
    assert!(list_repos_read_only(dir.path()).is_empty());
    list_repos(&ctx(dir.path()), false).unwrap();
    assert_eq!(read(dir.path(), "repos.json"), text);
}

#[test]
fn special_files_are_never_opened() {
    let dir = home(None, None);
    let path = dir.path().join("state/repos.json");
    #[cfg(unix)]
    {
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
    }
    #[cfg(not(unix))]
    fs::write(&path, "").unwrap();
    assert!(list_repos_read_only(dir.path()).is_empty());
}

#[test]
fn a_directory_at_a_registry_path_is_an_internal_write_error() {
    for name in ["repos.json", "repo-paths.json"] {
        let dir = home(Some(r#"{"/a":{"key":"k","path":"/a","lastUsed":1}}"#), None);
        let path = dir.path().join("state").join(name);
        fs::remove_file(&path).ok();
        fs::create_dir(&path).unwrap();
        let error = remove_repo(&ctx(dir.path()), "k").unwrap_err();
        assert_eq!(error.code, Code::Internal);
        assert_eq!(error.message, "repository registry is not a file");
    }
}

#[test]
fn null_entries_and_string_alias_files_are_rewritten_as_objects() {
    const REG: &str = r#"{"a":{"key":"k","path":"/a","lastUsed":1},"/b":null}"#;
    let dir = home(Some(REG), Some(r#""a""#));
    let repos = list_repos_read_only(dir.path());
    assert_eq!(repos.len(), 1);
    // Removing "k" deletes the root "a" from the string alias file, so it becomes {}.
    remove_repo(&ctx(dir.path()), "k").unwrap();
    assert_eq!(read(dir.path(), "repos.json"), r#"{"/b":null}"#);
    assert_eq!(read(dir.path(), "repo-paths.json"), "{}");
}
