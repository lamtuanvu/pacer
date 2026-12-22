#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A5: discovery Pair with the core off is handed to the enabled, granted plugins that
//! contribute `pairing`, through this process's own plugin host. Every plugin is a `/bin/sh`
//! program in the sandbox's own `PACER_HOME`; nothing touches an installed plugin, a real network
//! or the real home. The core must never be reached.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Instant};

const KEY: &str = "0123456789abcdef0123456789abcdef";
const PEER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
const MINE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";
/// A hint that must never be written to a log: pairing values are the machine's own words.
const HINT: &str = "hint-never-logged-7f3a";

/// A pairing plugin. `mode` (a file beside it) picks the answer to `pairing.start`: `accept`,
/// `refuse`, `hang` (never answers), `crash` (exits), `garbage` (a line that is not JSON, then exits) or
/// `badshape` (`accepted` is not a boolean). Every request is appended to `seen.txt`.
const SCRIPT: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) continue;; esac
  mode=$(cat mode 2>/dev/null)
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"pairing\"],\"features\":[]}";;
    *'"method":"pairing.start"'*)
      printf '%s\n' "$line" >> seen.txt
      case "$mode" in
        accept) reply "$id" '{"accepted":true}';;
        refuse) reply "$id" '{"accepted":false}';;
        hang) while :; do sleep 1; done;;
        crash) exit 3;;
        garbage) echo 'this is not json'; exit 0;;
        badshape) reply "$id" '{"accepted":"yes"}';;
      esac;;
    *) reply "$id" '{}';;
  esac
done
"#;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";

fn off() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.to_owned());
    Sandbox::new(opts)
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// Installs the plugin `id`; `pairing` false leaves the contribution out of its manifest.
fn install(sb: &Sandbox, id: &str, mode: &str, pairing: bool) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Only a pairing plugin declares `net.p2p` (the host loads the capability for no other).
    let capabilities = if pairing {
        json!([{"name": "log"}, {"name": "net.p2p"}])
    } else {
        json!([{"name": "log"}])
    };
    let contributes = if pairing {
        json!({"pairing": {}})
    } else {
        json!({"mcpTools": []})
    };
    let manifest = json!({
        "id": id, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": capabilities, "contributes": contributes,
    });
    let file = dir.join("pacer-plugin.json");
    fs::write(&file, manifest.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(dir.join("run.sh"), SCRIPT).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("mode"), mode).unwrap();
    dir
}

fn enable(sb: &Sandbox, service: &Service, id: &str) {
    ok(
        sb,
        service,
        "plugin.enable",
        json!({"id": id, "grant": true}),
    );
}

fn state_path(sb: &Sandbox) -> PathBuf {
    sb.pacer_home().join("discovery/state.json")
}

/// A state with one found, prompted machine.
fn found(sb: &Sandbox) {
    let state = json!({
        "rev": 1, "networksRev": 1, "enabled": true,
        "networks": {KEY: {"label": "Home", "advertise": true, "discoveryId": MINE, "muted": false}},
        "silenced": {},
        "seen": {PEER: {"discoveryId": PEER, "name": "studio", "version": "1", "hints": HINT,
            "network": KEY, "firstSeen": 100, "lastSeen": 100, "promptedAt": 100}},
        "prompts": [],
    });
    fs::create_dir_all(sb.pacer_home().join("discovery")).unwrap();
    fs::write(state_path(sb), state.to_string()).unwrap();
}

fn read_state(sb: &Sandbox) -> Value {
    serde_json::from_slice(&fs::read(state_path(sb)).unwrap_or_default()).unwrap_or(Value::Null)
}

fn pair(sb: &Sandbox, service: &Service) -> Value {
    ok(
        sb,
        service,
        "discovery.respond",
        json!({"discoveryId": PEER, "action": "pair"}),
    )["pairing"]
        .clone()
}

fn asked(plugin: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(plugin.join("seen.txt"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn handed_over_at(sb: &Sandbox) -> Value {
    read_state(sb)["seen"][PEER]["handedOverAt"].clone()
}

/// Every byte the plugin host and the service wrote about plugins.
fn logs(sb: &Sandbox) -> String {
    let mut text = sb.stderr_lines().join("\n");
    let dir = sb.pacer_home().join("plugins");
    for path in walk(&dir)
        .into_iter()
        .chain(walk(&sb.pacer_home().join("logs")))
    {
        if path.extension().is_some_and(|e| e == "log") {
            text.push_str(&fs::read_to_string(path).unwrap_or_default());
        }
    }
    text
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// An enabled, granted plugin that contributes `pairing` answers, and the prompt closes. It was
/// told the machine's three values and nothing else, and none of them reached a log.
#[test]
fn an_accepting_plugin_takes_the_hand_over_and_the_prompt_closes() {
    let sb = off();
    let plugin = install(&sb, "fx-pair", "accept", true);
    found(&sb);
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-pair");

    let reply = pair(&sb, &service);
    assert_eq!(reply, json!({"handedOver": true, "plugin": "fx-pair"}));
    assert!(handed_over_at(&sb).is_number(), "{}", read_state(&sb));
    let told = asked(&plugin);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["method"], "pairing.start");
    assert_eq!(
        told[0]["params"],
        json!({"discoveryId": PEER, "name": "studio", "hints": HINT})
    );
    assert!(!logs(&sb).contains(HINT), "a pairing value reached a log");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// A plugin that is disabled is never asked, even though it contributes `pairing`.
#[test]
fn a_disabled_plugin_is_not_asked() {
    let sb = off();
    let plugin = install(&sb, "fx-pair", "accept", true);
    found(&sb);
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-pair");
    ok(&sb, &service, "plugin.disable", json!({"id": "fx-pair"}));

    assert_eq!(pair(&sb, &service), json!({"handedOver": false}));
    assert!(asked(&plugin).is_empty());
    assert!(handed_over_at(&sb).is_null());
    assert!(!sb.marker_present());
}

/// A plugin the person has not granted is never started, and a plugin that does not contribute
/// `pairing` is never asked.
#[test]
fn a_plugin_without_a_grant_or_a_pairing_contribution_is_not_asked() {
    let sb = off();
    let ungranted = install(&sb, "fx-ungranted", "accept", true);
    let other = install(&sb, "fx-other", "accept", false);
    found(&sb);
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-other");

    assert_eq!(pair(&sb, &service), json!({"handedOver": false}));
    assert!(asked(&ungranted).is_empty());
    assert!(
        !ungranted.join("seen.txt").exists() && !ungranted.join("pid.txt").exists(),
        "the ungranted plugin ran"
    );
    assert!(asked(&other).is_empty());
    assert!(handed_over_at(&sb).is_null());
}

/// A plugin that never answers uses up the 10 s budget; Pair then answers `handedOver: false`,
/// and the plugin after it is not tried.
#[test]
fn a_plugin_that_times_out_ends_the_hand_over_within_the_budget() {
    let sb = off();
    let slow = install(&sb, "fx-a-slow", "hang", true);
    let later = install(&sb, "fx-b-later", "accept", true);
    found(&sb);
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-a-slow");
    enable(&sb, &service, "fx-b-later");

    let started = Instant::now();
    assert_eq!(pair(&sb, &service), json!({"handedOver": false}));
    let took = started.elapsed();
    assert!(
        took.as_secs_f64() > 8.0 && took.as_secs_f64() < 14.0,
        "{took:?}"
    );
    assert_eq!(asked(&slow).len(), 1);
    assert!(asked(&later).is_empty(), "the budget was already used up");
    assert!(handed_over_at(&sb).is_null());
    // The service answers afterwards.
    ok(&sb, &service, "discovery.list", json!({}));
}

/// A plugin that crashes does not fail Pair: the next one is asked, and the service lives on.
#[test]
fn a_plugin_that_crashes_is_skipped_and_the_next_accepts() {
    let sb = off();
    let crashing = install(&sb, "fx-a-crash", "crash", true);
    let good = install(&sb, "fx-b-good", "accept", true);
    found(&sb);
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-a-crash");
    enable(&sb, &service, "fx-b-good");

    let reply = pair(&sb, &service);
    assert_eq!(reply, json!({"handedOver": true, "plugin": "fx-b-good"}));
    assert_eq!(asked(&crashing).len(), 1);
    assert_eq!(asked(&good).len(), 1);
    assert!(!logs(&sb).contains(HINT), "a pairing value reached a log");
}

/// A crash alone hands nothing over and writes nothing.
#[test]
fn a_crashing_plugin_alone_hands_nothing_over() {
    let sb = off();
    install(&sb, "fx-crash", "crash", true);
    found(&sb);
    let before = fs::read(state_path(&sb)).unwrap();
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-crash");
    assert_eq!(pair(&sb, &service), json!({"handedOver": false}));
    assert_eq!(fs::read(state_path(&sb)).unwrap(), before);
}

/// Output the host cannot read, or a result of the wrong shape, counts as not accepting.
#[test]
fn malformed_output_counts_as_not_accepting() {
    let sb = off();
    let garbage = install(&sb, "fx-a-garbage", "garbage", true);
    let shape = install(&sb, "fx-b-shape", "badshape", true);
    found(&sb);
    let service = sb.serve_ready();
    enable(&sb, &service, "fx-a-garbage");
    enable(&sb, &service, "fx-b-shape");

    assert_eq!(pair(&sb, &service), json!({"handedOver": false}));
    assert_eq!(asked(&shape).len(), 1);
    assert!(!asked(&garbage).is_empty());
    assert!(handed_over_at(&sb).is_null());
    assert!(!logs(&sb).contains(HINT), "a pairing value reached a log");
    assert!(!sb.marker_present());
}

/// Two plugins contribute: they are asked in id order, a refusal passes to the next, and the
/// first to accept ends it (the one after it is not asked).
#[test]
fn two_plugins_are_asked_in_order_until_one_accepts() {
    let sb = off();
    let first = install(&sb, "fx-a-refuses", "refuse", true);
    let second = install(&sb, "fx-b-accepts", "accept", true);
    let third = install(&sb, "fx-c-never", "accept", true);
    found(&sb);
    let service = sb.serve_ready();
    for id in ["fx-a-refuses", "fx-b-accepts", "fx-c-never"] {
        enable(&sb, &service, id);
    }

    let reply = pair(&sb, &service);
    assert_eq!(reply, json!({"handedOver": true, "plugin": "fx-b-accepts"}));
    assert_eq!(asked(&first).len(), 1);
    assert_eq!(asked(&second).len(), 1);
    assert!(asked(&third).is_empty());
    assert!(handed_over_at(&sb).is_number());
}

/// With no pairing plugin at all, Pair hands nothing over (as with the core on).
#[test]
fn with_no_pairing_plugin_nothing_is_handed_over() {
    let sb = off();
    found(&sb);
    let service = sb.serve_ready();
    assert_eq!(pair(&sb, &service), json!({"handedOver": false}));
    assert!(handed_over_at(&sb).is_null());
    assert!(!sb.marker_present());
}
