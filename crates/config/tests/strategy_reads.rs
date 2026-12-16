#![allow(clippy::unwrap_used)]

use pacer_config::strategy::{
    LEGACY_HINT, StrategyError, list_strategy_reads, load_strategy, show_strategy,
    validate_strategy,
};
use serde_json::json;
use std::fs;

#[test]
fn defaults_and_errors_match_strategy_contract() {
    let path = std::path::Path::new("/x.yaml");
    let raw = json!({"planner":"claude-code","accounts":{"claude":{"kind":"claude"},"codex":{"kind":"codex"},"cursor":{"kind":"cursor","cooldown":"6h"}},"routing":[{"default":["codex","cursor"]}]});
    let s = validate_strategy(&raw, path, "default").unwrap();
    assert_eq!(s["pacing"]["policy"], "priority", "{s}");
    assert_eq!(s["pacing"]["plannerReserve"], 15);
    assert_eq!(s["pacing"]["plannerReserveHeadroom"], 25);
    assert_eq!(s["pacing"]["plannerProbe"], "ask");
    assert_eq!(s["pacing"]["aheadThreshold"], 10);
    assert_eq!(s["pacing"]["behindThreshold"], -10);
    assert_eq!(s["pacing"]["accounts"], "spread");
    assert_eq!(s["pacing"]["fillThreshold"], 90);
    assert_eq!(s["pacing"]["balance"], "off");
    assert_eq!(s["pacing"]["plannerTierFallback"], "on");
    assert_eq!(s["providers"]["cursor"]["cooldownS"], 21600);
    assert_eq!(
        s["routing"],
        json!([{"kinds":null,"executors":["codex","cursor"]}])
    );
    let bad = json!({"planner":"gemini","accounts":{"cursor":{"kind":"cursor","usage":"nonsense"}},"pacing":{"policy":"fastest"},"routing":[{"kinds":["tests","dance"],"executors":["nobody"]}]});
    let Err(StrategyError::Invalid { problems, .. }) = validate_strategy(&bad, path, "default")
    else {
        panic!("expected strategy error")
    };
    for needle in [
        "pacing.policy must be one of",
        "unknown kind \"dance\"",
        "unknown provider \"nobody\"",
    ] {
        assert!(
            problems.iter().any(|p| p.contains(needle)),
            "{needle}: {problems:?}"
        );
    }
}

#[test]
fn a_legacy_providers_strategy_is_refused_not_converted() {
    let path = std::path::Path::new("/x.yaml");
    let raw = json!({"planner":"claude-code","providers":{"claude-code":{}}});
    let error = validate_strategy(&raw, path, "default").unwrap_err();
    assert!(matches!(error, StrategyError::Legacy(_)), "{error}");
    assert_eq!(error.hint(), Some(LEGACY_HINT));
    assert!(error.to_string().contains("providers"), "{error}");
}

#[test]
fn modern_accounts_derive_sources_runners_and_aliases() {
    let raw = json!({"accounts":{"claude":{"kind":"claude"},"work":{"kind":"codex","home":"~/.codex-work"},"team":{"kind":"codex","orca_account":"team-id"},"endpoint":{"kind":"endpoint","usage":"quota","quota_source":"arkcli"},"local":{"kind":"endpoint","usage":"unmetered"}},"planner":{"agent":"claude-code","account":"claude"},"runners":{"work":{"agent":"codex","account":"work"},"seed":{"agent":"opencode","account":"endpoint","model":"coding-plan/seed"},"local":{"agent":"opencode","account":"local","model":"ollama/qwen3"}}});
    let s = validate_strategy(&raw, std::path::Path::new("strategy.yaml"), "default").unwrap();
    assert_eq!(s["accounts"]["work"]["source"], "pacer");
    assert_eq!(s["accounts"]["team"]["source"], "orca");
    assert_eq!(
        s["providers"]["opencode#endpoint"]["model"],
        "coding-plan/seed"
    );
    assert_eq!(
        s["pacing"]["order"],
        json!([
            "claude-code",
            "codex#work",
            "opencode#endpoint",
            "opencode#local"
        ])
    );
}

#[test]
fn plugin_dispatch_and_messaging_sections_normalize_and_reject_unknown_keys() {
    let path = std::path::Path::new("strategy.yaml");
    let base = json!({"planner":"codex","accounts":{"codex":{"kind":"codex"}}});
    let mut raw = base.clone();
    raw["plugins"] = json!({"policy":{"mode":"closed"},"disabled":["pacer-usage"],"installed":{"acme":{"version":"1.2.0","capabilities":["tasks.read"],"policy":true,"workflows":["demo"],"mcpTools":["echo"],"commands":[],"agentSkills":["design"],"canvasChecks":["design"],"surfaces":[]}},"config":{"acme":{"region":"eu"}}});
    raw["dispatch"] = json!({});
    raw["messaging"] = json!({"rules":[{"effect":"deny","from_kind":"external"}]});
    let parsed = validate_strategy(&raw, path, "default").unwrap();
    assert_eq!(parsed["plugins"]["policy"]["mode"], "closed");
    // Workflows are kept; empty surfaces are omitted (parity with TypeScript setPluginGrant).
    assert_eq!(
        parsed["plugins"]["installed"]["acme"]["workflows"],
        json!(["demo"])
    );
    let acme = &parsed["plugins"]["installed"]["acme"];
    assert_eq!(acme["mcpTools"], json!(["echo"]));
    assert!(acme.get("commands").is_none());
    assert_eq!(acme["agentSkills"], json!(["design"]));
    assert_eq!(acme["canvasChecks"], json!(["design"]));
    let mut unnamed = raw.clone();
    unnamed["plugins"]["installed"]["acme"]["commands"] = json!([1]);
    assert!(validate_strategy(&unnamed, path, "default").is_err());
    let mut skills = raw.clone();
    skills["plugins"]["installed"]["acme"]["agentSkills"] = json!([1]);
    assert!(validate_strategy(&skills, path, "default").is_err());
    let mut checks = raw.clone();
    checks["plugins"]["installed"]["acme"]["canvasChecks"] = json!([1]);
    assert!(validate_strategy(&checks, path, "default").is_err());
    assert!(
        parsed["plugins"]["installed"]["acme"]
            .get("surfaces")
            .is_none()
    );
    assert_eq!(parsed["dispatch"]["steps"][0]["capacity"], "comfortable");
    assert_eq!(parsed["messaging"]["message"]["max_bytes"], 65536);
    raw["dispatch"] = json!({"engine":"remote","hidden":true});
    raw["messaging"] = json!({"hidden":true});
    let Err(StrategyError::Invalid { problems, .. }) = validate_strategy(&raw, path, "default")
    else {
        panic!("expected section errors")
    };
    assert!(problems.contains(&"Invalid dispatch configuration".into()));
    assert!(problems.contains(&"messaging: Invalid messaging configuration".into()));
}

#[test]
fn hosts_preserve_defaults_and_report_unknown_keys() {
    let path = std::path::Path::new("strategy.yaml");
    let mut raw = json!({"planner":"codex","accounts":{"codex":{"kind":"codex"}},"hosts":{"build":{"ssh":"worker-1","repos":{"github.com/org/repo":"/srv/repo"},"accounts":{"work":{"home":"/srv/codex"}}}}});
    let s = validate_strategy(&raw, path, "default").unwrap();
    assert_eq!(s["hosts"]["build"]["maxTasks"], 2);
    assert_eq!(s["hosts"]["build"]["paused"], false);
    raw["hosts"]["build"]["extra"] = json!(true);
    let Err(StrategyError::Invalid { problems, .. }) = validate_strategy(&raw, path, "default")
    else {
        panic!("expected host error")
    };
    assert!(problems.contains(&"hosts.build: unknown key extra".into()));
}

#[test]
fn runner_model_declarations_normalize_and_reject_duplicates() {
    let mut raw = json!({"planner":"claude-code","accounts":{"claude-code":{"kind":"claude"},"codex":{"kind":"codex"}},"runners":{"codex":{"models":[{"id":"provider/a","tier":"medium"}]}}});
    let path = std::path::Path::new("strategy.yaml");
    let s = validate_strategy(&raw, path, "default").unwrap();
    assert_eq!(
        s["runners"]["codex"]["models"],
        json!([{"id":"provider/a","tier":"medium","strengths":[]}])
    );
    raw["runners"]["codex"]["models"] = json!([{"id":"x"},{"id":"x"}]);
    assert!(validate_strategy(&raw, path, "default").is_err());
}

#[test]
fn named_reads_keep_yaml_and_isolate_invalid_entries() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert!(matches!(
        load_strategy(home),
        Err(StrategyError::Missing(_))
    ));
    fs::create_dir(home.join("strategies")).unwrap();
    let yaml = "# A work plan\nplanner: codex\naccounts:\n  codex: {kind: codex}\n";
    fs::write(home.join("strategy.yaml"), yaml).unwrap();
    fs::write(home.join("strategies/work.yaml"), yaml).unwrap();
    fs::write(home.join("strategies/broken.yaml"), "planner: [oops\n").unwrap();
    assert_eq!(show_strategy(home, "work").unwrap()["yaml"], yaml);
    assert_eq!(show_strategy(home, "work").unwrap()["active"], false);
    fs::write(home.join("active"), "work\n").unwrap();
    assert_eq!(load_strategy(home).unwrap()["name"], "work");
    assert_eq!(show_strategy(home, "work").unwrap()["active"], true);
    let list = list_strategy_reads(home).unwrap();
    assert_eq!(list[0]["name"], "default");
    assert_eq!(
        list[1],
        json!({"name":"broken","active":false,"summary":"Invalid or missing strategy","description":""})
    );
    assert_eq!(list[2]["description"], "A work plan");
}

#[test]
fn the_shipped_example_strategy_loads() {
    let text = include_str!("../../../examples/strategy.yaml");
    let strategy =
        pacer_config::Strategy::parse(text, std::path::Path::new("strategy.yaml"), "default")
            .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(strategy.planner.agent, "claude-code");
    assert_eq!(strategy.routed(None).len(), 5);
}

/// `Bun.YAML.parse` reads an empty or comment-only document as null, which is refused as a top level
/// that is not a mapping (not as a YAML syntax error).
#[test]
fn an_empty_or_comment_only_strategy_is_not_a_mapping() {
    for text in ["", "\n", "# nothing here\n", "---\n"] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("strategy.yaml"), text).unwrap();
        let Err(StrategyError::Invalid { problems, .. }) = load_strategy(dir.path()) else {
            panic!("expected an invalid strategy for {text:?}");
        };
        assert_eq!(problems, ["top level must be a mapping"], "{text:?}");
    }
}
