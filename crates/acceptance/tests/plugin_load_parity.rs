//! OP1: the load decision for a folder plugin's manifest is the TypeScript registry's. Each
//! case in `support/plugin_load_parity_cases.json` was listed by the real `PluginRegistry`
//! (`scripts/gen-plugin-load-parity-cases.ts`); this suite installs the same manifest in a
//! sandbox home and asserts `plugin.list` agrees: the same state and error text.
//! Core off, stub `/bin/sh` entries only.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";
const CASES: &str = include_str!("support/plugin_load_parity_cases.json");

fn install(sb: &Sandbox, folder: &str, manifest: &Value) {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(folder);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let file = dir.join("pacer-plugin.json");
    fs::write(&file, manifest.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(dir.join("run.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn listed(sb: &Sandbox, service: &pacer_acceptance::Service, id: &str) -> Value {
    let reply = sb.http(service, "plugin.list", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["plugins"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

#[test]
fn folder_manifests_load_or_are_refused_as_the_typescript_registry_decides() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    assert!(cases.len() > 60, "{} cases", cases.len());
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.to_owned());
    let sb = Sandbox::new(opts);
    let service = sb.serve_ready();
    let (mut refused, mut loaded, mut shadows) = (0, 0, 0);
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let folder = case["folder"].as_str().unwrap();
        install(&sb, folder, &case["manifest"]);
        let row = listed(&sb, &service, folder);
        assert_ne!(row, Value::Null, "{name}: not listed");
        // Refused or loaded, the state and the text (a refusal, or what a loaded plugin needs
        // granted) are the TypeScript registry's.
        assert_eq!(row["state"], case["state"], "{name}: {row}");
        assert_eq!(row["error"], case["error"], "{name}");
        // Which plugin the row is: a folder that shadows a bundled plugin leaves the bundled row.
        assert_eq!(row["bundled"], case["bundled"], "{name}: {row}");
        assert_eq!(row["version"], case["version"], "{name}: {row}");
        shadows += usize::from(case["bundled"] == true);
        if case["state"] == "refused" {
            refused += 1;
        } else {
            loaded += 1;
        }
    }
    assert!(
        refused >= 25 && loaded >= 30,
        "{refused} refused, {loaded} loaded"
    );
    assert!(shadows >= 10, "{shadows} shadowing folders");
}

/// Executors and agent sessions load and can be granted (they are never called).
#[test]
fn a_folder_executor_loads_and_is_granted() {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.to_owned());
    let sb = Sandbox::new(opts);
    let manifest = json!({
        "id": "fx-exec", "version": "1.0.0", "publisher": "fixture", "host": "^1.13",
        "entry": "run.sh", "contributes": {"executor": {"backends": ["direct"]}, "agentSession": {}}
    });
    install(&sb, "fx-exec", &manifest);
    let service = sb.serve_ready();
    assert_eq!(listed(&sb, &service, "fx-exec")["state"], "needs_grant");
    let reply = sb.http(
        &service,
        "plugin.enable",
        json!({"id": "fx-exec", "grant": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let row = listed(&sb, &service, "fx-exec");
    assert_eq!(row["state"], "idle", "{row}");
    assert_eq!(
        row["contributes"].as_array().map(Vec::len),
        Some(2),
        "{row}"
    );
}
