#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn node_path_join_matches_node_path_join() {
    for (name, joined) in [
        ("a/../b", "/h/b"),
        (".", "/h"),
        ("/abs", "/h/abs"),
        ("a//b/", "/h/a/b/"),
        ("strategies/work.yaml", "/h/strategies/work.yaml"),
        ("strategies/x/../work.yaml", "/h/strategies/work.yaml"),
        ("strategies/../../../../x.yaml", "/x.yaml"),
    ] {
        assert_eq!(
            node_path_join(Path::new("/h"), name),
            Path::new(joined),
            "{name:?}"
        );
    }
}

#[test]
fn native_load_answers_every_former_forward_class() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let path = home.join("strategy.yaml");
    // A missing file and schema problems were always native.
    assert!(matches!(native_load(home), Some(Err(StrategyError::Missing(_)))));
    fs::write(&path, "planner: nobody\n").unwrap();
    assert!(matches!(native_load(home), Some(Err(StrategyError::Invalid { .. }))));
    // Runtime-only text is answered with Rust's message (S0/Q1).
    for text in [
        "planner: [\n",
        "",
        "\tplanner: nobody\n",
        "a: 1\n---\nb: 2\n",
        "<<: {a: 1}\n",
        "a: &k {b: 1}\nc: *k\n",
        "a:\n  __proto__: {}\n",
    ] {
        fs::write(&path, text).unwrap();
        assert!(native_load(home).is_some(), "{text:?}");
    }
    fs::write(
        &path,
        "planner: claude-code\nproviders: {claude-code: {}}\nterminal: {open: \"x {cmd} '\"}\n",
    )
    .unwrap();
    assert!(matches!(native_load(home), Some(Err(StrategyError::Other(_)))));
    // A directory at the strategy path is an I/O answer, not a forward.
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(native_load(home).is_some_and(|load| load.is_err()));
    fs::remove_dir(&path).unwrap();
    // `path.join` resolves these active names where `Path::join` differed; Rust now reads
    // the same file Node would instead of forwarding.
    fs::write(&path, "planner: claude-code\nproviders: {claude-code: {}}\n").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("work.yaml"), "planner: nobody\n").unwrap();
    let absolute = elsewhere.path().join("work");
    for active in [absolute.to_str().unwrap(), "x/../work", ".//work", ".."] {
        fs::write(home.join("active"), active).unwrap();
        assert!(native_load(home).is_some(), "{active:?}");
    }
    fs::write(home.join("active"), "work\n").unwrap();
    assert!(matches!(native_load(home), Some(Err(StrategyError::Missing(_)))));
    // A home with `..` is normalised the way Node normalises it.
    assert!(native_load(&home.join("x/../y")).is_some());
}
