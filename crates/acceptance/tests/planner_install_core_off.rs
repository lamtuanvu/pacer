#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A4 (S1-X13): `config.set planner` with `integrations: "install"` runs the agent-connect
//! transaction natively with the core off, in a temporary HOME with stub agent CLIs.
use pacer_acceptance::{Opts, Recipe, Sandbox};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  cursor: {kind: cursor, usage: unmetered, usage_source: unmetered}\n  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\nrunners:\n  claude-code: {}\n  \"opencode#ext\": {model: ext/mx}\nrouting:\n  - default: [claude-code]\n";

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(STRATEGY.into()),
        ..Opts::core_off()
    });
    for name in [
        "launchctl",
        "systemctl",
        "claude",
        "codex",
        "cursor",
        "cursor-agent",
        "opencode",
    ] {
        sb.stub(name, Recipe::Broken);
    }
    let stable = sb.home().join("pacer-stub");
    fs::write(&stable, "fixture").unwrap();
    sb.set_env("PACER_BIN", &stable.to_string_lossy());
    sb
}

fn set(
    sb: &Sandbox,
    service: &pacer_acceptance::Service,
    value: &str,
    integrations: &str,
) -> Value {
    sb.http(
        service,
        "config.set",
        json!({"key": "planner", "value": value, "integrations": integrations}),
    )
    .json()
}

fn strategy(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap()
}

#[test]
fn every_planner_installs_and_retires_the_previous_one_with_the_core_off() {
    let sb = sandbox();
    let service = sb.serve_ready();
    for (value, folder) in [
        ("codex", ".codex"),
        ("cursor", ".cursor"),
        ("opencode#ext", ".config/opencode"),
        ("claude-code", ".claude"),
    ] {
        let body = set(&sb, &service, value, "install");
        assert_eq!(body["result"]["key"], "planner", "{body}");
        assert!(
            body["result"]["diff"]
                .as_str()
                .unwrap()
                .contains("+planner:"),
            "{body}"
        );
        assert!(
            sb.home().join(folder).is_dir(),
            "{value}: no {folder}\n{body}"
        );
        assert!(
            strategy(&sb).contains(&format!("planner: {value}")),
            "{value}"
        );
    }
    // Each hop retired its predecessor: only the last planner still names itself in its folder.
    for gone in [".codex", ".cursor"] {
        assert!(
            !mentions(&sb.home().join(gone), "--planner"),
            "{gone} kept pacer"
        );
    }
    assert!(mentions(
        &sb.home().join(".claude"),
        "--planner claude-code"
    ));
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn mentions(dir: &std::path::Path, needle: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            mentions(&path, needle)
        } else {
            fs::read_to_string(&path).is_ok_and(|text| text.contains(needle))
        }
    })
}

#[test]
fn a_failed_install_rolls_the_strategy_back() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let before = strategy(&sb);
    // A file where the agent folder belongs makes the connect fail.
    fs::write(sb.home().join(".codex"), "not a folder").unwrap();
    let body = set(&sb, &service, "codex", "install");
    assert!(body["error"].is_object(), "{body}");
    assert_eq!(strategy(&sb), before);
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn skip_and_an_unchanged_planner_install_nothing() {
    let sb = sandbox();
    let service = sb.serve_ready();
    let body = set(&sb, &service, "codex", "skip");
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert!(!sb.home().join(".codex").exists());
    // The strategy now names codex: installing it again is a no-op edit.
    let same = set(&sb, &service, "codex", "install");
    assert_eq!(same["result"]["diff"], "", "{same}");
    assert!(!sb.home().join(".codex").exists());
    let missing = sb
        .http(
            &service,
            "config.set",
            json!({"key": "planner", "value": "claude-code"}),
        )
        .json();
    assert_eq!(missing["error"]["code"], "invalid_input", "{missing}");
}
