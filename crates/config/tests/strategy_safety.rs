#![allow(clippy::unwrap_used)]

use pacer_config::strategy::{
    StrategyError, load_strategy, named_strategy_path, show_strategy, strategy_path,
    valid_strategy_name,
};
use serde_json::json;
use std::{fs, path::Path, time::Instant};

const BASE: &str = "planner: codex\naccounts:\n  codex: {kind: codex}\n";

fn problems(error: StrategyError) -> String {
    match error {
        StrategyError::Invalid { message, .. } => message,
        other => panic!("expected an invalid strategy, got {other:?}"),
    }
}

/// The reviewer's reproduction: nine-way fan-out per level, eight levels.
fn alias_bomb(levels: usize) -> String {
    let mut text = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x]\n");
    for level in 1..levels {
        let refs = vec![format!("*a{}", level - 1); 9].join(", ");
        text.push_str(&format!("a{level}: &a{level} [{refs}]\n"));
    }
    text.push_str(BASE);
    text
}

#[test]
fn an_alias_bomb_is_refused_quickly_and_without_unbounded_memory() {
    for levels in [7, 8, 12] {
        let started = Instant::now();
        let error = Strategy::parse(&alias_bomb(levels)).unwrap_err();
        assert!(
            problems(error).contains("too many YAML aliases"),
            "{levels} levels"
        );
        assert!(
            started.elapsed().as_millis() < 1000,
            "{levels} levels took {:?}",
            started.elapsed()
        );
    }
}

#[test]
fn a_few_aliases_still_work() {
    let text = format!("{BASE}x-note: &n [a, b]\nx-copy: *n\n");
    // `x-` keys hold anchors for reuse and are ignored.
    assert!(Strategy::parse(&text).is_ok());
    let error = Strategy::parse(&format!("{BASE}note: 1\n")).unwrap_err();
    assert!(problems(error).contains("unknown key \"note\""));
}

#[test]
fn an_oversized_document_is_refused() {
    let text = format!("{BASE}# {}\n", "x".repeat(9 * 1024 * 1024));
    let error = Strategy::parse(&text).unwrap_err();
    assert!(problems(error).contains("too large"));
}

#[test]
fn merge_keys_are_refused_not_dropped() {
    let text = "planner: codex\naccounts:\n  codex: {<<: {usage: metered}, kind: codex}\n";
    let error = Strategy::parse(text).unwrap_err();
    assert!(problems(error).contains("merge keys (<<) are not supported"));
    let text = "planner: codex\naccounts:\n  base: &b {kind: codex}\n  codex:\n    <<: *b\n";
    assert!(
        problems(Strategy::parse(text).unwrap_err()).contains("merge keys (<<) are not supported")
    );
    // A quoted `<<` is an ordinary key, and a value `<<` is a string.
    let text = "planner: codex\naccounts:\n  codex: {kind: codex, note: \"<<\"}\n";
    assert!(Strategy::parse(text).is_ok());
}

#[test]
fn strategy_names_follow_r1() {
    for good in ["a", "work", "my-plan-2", &"a".repeat(40)] {
        assert!(valid_strategy_name(good), "{good}");
    }
    for bad in [
        "",
        "-x",
        "Work",
        "a b",
        "a/b",
        "../x",
        "/tmp/x",
        "a.b",
        &"a".repeat(41),
    ] {
        assert!(!valid_strategy_name(bad), "{bad}");
    }
    let home = Path::new("/home");
    assert!(named_strategy_path(home, "../evil").is_err());
    assert_eq!(
        named_strategy_path(home, "default").unwrap(),
        home.join("strategy.yaml")
    );
}

#[test]
fn an_active_name_that_leaves_the_strategies_directory_is_refused_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let outside = dir.path().join("outside");
    fs::create_dir_all(home.join("strategies")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("evil.yaml"), BASE).unwrap();
    for name in [
        outside.join("evil").to_str().unwrap().to_owned(),
        "../../outside/evil".to_owned(),
        "sub/evil".to_owned(),
        "..".to_owned(),
    ] {
        fs::write(home.join("active"), format!("{name}\n")).unwrap();
        assert!(
            problems(load_strategy(&home).unwrap_err()).contains("must match"),
            "load {name}"
        );
        assert!(strategy_path(&home).is_err(), "path {name}");
    }
    // Nothing outside was touched: no chmod of the parent, no rewrite.
    assert_eq!(fs::read_to_string(outside.join("evil.yaml")).unwrap(), BASE);
    use std::os::unix::fs::PermissionsExt;
    assert_ne!(
        fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn a_symlinked_named_strategy_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(home.join("strategies")).unwrap();
    let target = dir.path().join("elsewhere.yaml");
    fs::write(&target, BASE).unwrap();
    std::os::unix::fs::symlink(&target, home.join("strategies/linked.yaml")).unwrap();
    fs::write(home.join("strategy.yaml"), BASE).unwrap();
    fs::write(home.join("active"), "linked\n").unwrap();
    assert!(problems(load_strategy(&home).unwrap_err()).contains("symbolic link"));
    assert!(show_strategy(&home, "linked").is_err());
    // `strategy.yaml` itself may still be a link.
    fs::remove_file(home.join("active")).unwrap();
    fs::remove_file(home.join("strategy.yaml")).unwrap();
    std::os::unix::fs::symlink(&target, home.join("strategy.yaml")).unwrap();
    assert_eq!(load_strategy(&home).unwrap()["name"], json!("default"));
}

struct Strategy;
impl Strategy {
    fn parse(text: &str) -> Result<serde_json::Value, StrategyError> {
        pacer_config::strategy::parse_strategy(text, Path::new("strategy.yaml"), "default")
    }
}

#[test]
fn a_legacy_named_strategy_is_refused_by_show_and_use_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    fs::create_dir_all(home.join("strategies")).unwrap();
    fs::write(home.join("strategy.yaml"), BASE).unwrap();
    let legacy = "planner: claude-code\nproviders:\n  claude-code: {}\n";
    fs::write(home.join("strategies/old.yaml"), legacy).unwrap();
    assert!(matches!(
        show_strategy(home, "old"),
        Err(StrategyError::Legacy(_))
    ));
    assert!(matches!(
        pacer_config::strategy_write::use_strategy(home, "old"),
        Err(StrategyError::Legacy(_))
    ));
    assert!(!home.join("active").exists(), "use must not activate it");
    assert_eq!(
        fs::read_to_string(home.join("strategies/old.yaml")).unwrap(),
        legacy
    );
}
