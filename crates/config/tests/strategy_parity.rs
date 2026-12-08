#![allow(clippy::unwrap_used)]

use pacer_config::strategy::{StrategyError, validate_strategy};
use serde_json::Value;
use std::path::Path;

#[test]
fn normalized_strategies_and_errors_match_typescript_goldens() {
    for case in [
        include_str!("../../../test/fixtures/strategy-read/cases.json"),
        include_str!("../../../test/fixtures/strategy-read/refinements.json"),
        include_str!("../../../test/fixtures/strategy-read/boundaries.json"),
    ]
    .into_iter()
    .flat_map(|fixture| {
        serde_json::from_str::<Value>(fixture)
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }) {
        let name = case["name"].as_str().unwrap();
        let result = validate_strategy(&case["raw"], Path::new("strategy.yaml"), name);
        if case["raw"].get("providers").is_some() {
            // R7a: the legacy schema is refused, whatever the TypeScript golden says.
            assert!(
                matches!(result, Err(StrategyError::Legacy(_))),
                "case {name}"
            );
            continue;
        }
        if let Some(expected) = case.get("expected") {
            // The `legacy` marker went with the legacy schema (R7a).
            let mut expected = expected.clone();
            expected.as_object_mut().unwrap().remove("legacy");
            assert_eq!(result.unwrap(), expected, "case {name}");
        } else {
            let Err(StrategyError::Invalid { problems, .. }) = result else {
                panic!("case {name}: expected validation error")
            };
            assert_eq!(Value::from(problems), case["problems"], "case {name}");
        }
    }
}

#[test]
fn isolated_named_reads_match_typescript_results_and_yaml() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/strategy-read/named.json"
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (relative, text) in fixture["files"].as_object().unwrap() {
        let path = dir.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // The golden predates R7a; the same files in the accounts schema.
        let text = text
            .as_str()
            .unwrap()
            .replace("providers:", "accounts:")
            .replace("claude-code: {}", "claude-code: {kind: claude}")
            .replace("codex: {}", "codex: {kind: codex}");
        std::fs::write(path, text).unwrap();
    }
    std::fs::write(
        dir.path().join("active"),
        fixture["active"].as_str().unwrap(),
    )
    .unwrap();
    // Without the legacy order inference, the default file has no explicit pacing order.
    let mut list = fixture["expected"]["list"].clone();
    list[0]["summary"] = "Configured executors, Claude keeps 15%".into();
    assert_eq!(
        pacer_config::strategy::list_strategy_reads(dir.path()).unwrap(),
        list
    );
    assert_eq!(
        pacer_config::strategy::show_strategy(dir.path(), "work").unwrap(),
        {
            let mut show = fixture["expected"]["show"].clone();
            show["yaml"] = std::fs::read_to_string(dir.path().join("strategies/work.yaml"))
                .unwrap()
                .into();
            show
        }
    );
    // The loaded strategy is the active one. Its runners and accounts differ from the legacy
    // golden (R7a), so the whole typed model is compared with a Rust-owned golden.
    let load = pacer_config::strategy::load_strategy(dir.path()).unwrap();
    assert_eq!(load["name"], fixture["expected"]["load"]["name"]);
    assert_eq!(load["pacing"], fixture["expected"]["load"]["pacing"]);
    assert!(load.get("legacy").is_none());
    let golden =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/named-load.json");
    let mut text = serde_json::to_string_pretty(&load).unwrap();
    text.push('\n');
    if std::env::var_os("PACER_UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden, &text).unwrap();
    }
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(&golden).unwrap()).unwrap();
    assert_eq!(
        load, expected,
        "the typed model changed; review, then PACER_UPDATE_GOLDEN=1"
    );
}

#[test]
fn account_boundaries_match_typescript() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/strategy-read/account-parity.json"
    ))
    .unwrap();
    for case in cases.as_array().unwrap() {
        let result = validate_strategy(&case["raw"], Path::new("strategy.yaml"), "parity");
        assert_eq!(
            result.is_ok(),
            case["valid"].as_bool().unwrap(),
            "{}: {result:?}",
            case["name"]
        );
    }
}
