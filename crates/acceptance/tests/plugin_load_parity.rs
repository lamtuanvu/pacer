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
    let mut rows: Vec<Value> = reply.json()["result"]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["id"] == id)
        .cloned()
        .collect();
    // The TypeScript registry keeps one entry per id. A folder that is not hidden by the bundled
    // plugin it is named after shows here as a second row, after the bundled one.
    assert!(rows.len() <= 1, "{id} is listed {} times", rows.len());
    rows.pop().unwrap_or(Value::Null)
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

/// Answers the handshake; on `diagnostic.ping` asks the host for one signature first and keeps
/// the reply in `answer.txt`. `ran.txt` shows that the entry was started at all.
const SIGNER: &str = r#"#!/bin/sh
: > ran.txt
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"9.9.9\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[]}";;
    *'"method":"diagnostic.ping"'*)
      printf '{"jsonrpc":"2.0","id":9001,"method":"capability.identity.sign","params":{"purpose":"fx-sign","payload":"aGVsbG8="}}\n'
      IFS= read -r answer
      printf '%s\n' "$answer" > answer.txt
      reply "$id" '{}';;
    *) reply "$id" '{}';;
  esac
done
"#;

/// Two folders with the same manifest, program and stored grant: the one with its own name (and a
/// `./` entry) starts and signs; the one named like a bundled plugin is never started, signs
/// nothing and leaves the bundled plugin's row and answer in place.
#[test]
fn a_granted_folder_signs_and_one_that_shadows_a_bundled_plugin_does_not() {
    const SHADOW: &str = "pacer-ssh";
    let grant = "{version: 9.9.9, capabilities: [identity.sign], mcpTools: [], policy: false}";
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(format!(
        "{STRATEGY}plugins:\n  installed:\n    fx-signer: {grant}\n    {SHADOW}: {grant}\n"
    ));
    let sb = Sandbox::new(opts);
    let folder = |id: &str| sb.pacer_home().join("plugins").join(id);
    for id in ["fx-signer", SHADOW] {
        let manifest = json!({
            "id": id, "version": "9.9.9", "publisher": "fixture", "host": "^1.13",
            "entry": "./run.sh", "contributes": {"diagnostic": {}},
            "capabilities": [{"name": "identity.sign", "scopes": ["fx-sign"]}]
        });
        install(&sb, id, &manifest);
        fs::write(folder(id).join("run.sh"), SIGNER).unwrap();
    }
    let service = sb.serve_ready();
    let doctor = |id: &str| {
        let reply = sb.http(&service, "plugin.doctor", json!({"id": id}));
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.json()["result"]["reports"][0].clone()
    };

    // The shadow first, so nothing the other folder does can hide what it did.
    let report = doctor(SHADOW);
    let signed = fs::read_to_string(folder(SHADOW).join("answer.txt"));
    assert!(signed.is_err(), "signed for the shadow: {signed:?}");
    let ran = folder(SHADOW).join("ran.txt").exists();
    assert!(!ran, "the shadowing folder was started: {report}");
    assert_eq!(report["pid"], Value::Null, "{report}");
    let row = listed(&sb, &service, SHADOW);
    assert_eq!(row["bundled"], true, "{row}");
    assert_ne!(row["version"], "9.9.9", "{row}");

    let report = doctor("fx-signer");
    assert_eq!(report["ok"], true, "{report}");
    let answer = fs::read_to_string(folder("fx-signer").join("answer.txt")).unwrap();
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert!(answer["result"]["signature"].is_string(), "{answer}");

    let audit = fs::read_to_string(sb.pacer_home().join("logs/identity-audit.jsonl")).unwrap();
    let audit: Vec<Value> = audit
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0]["pluginId"], "fx-signer");
    assert_eq!(audit[0]["outcome"], "signed");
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
