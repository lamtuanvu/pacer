//! M3 N6a1: the bundled plugin registry with the TypeScript core off. `plugin.list` is compared
//! with what the TypeScript core answered for the same strategy file and plugin folders
//! (`scripts/m3-n6-fixtures.ts` writes `test/fixtures/m3-n6/plugin-list.json`), and the
//! enable/disable operations are exercised against the bundled rows. Sandbox homes only.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";

const IDS: [&str; 14] = [
    "assistant-executor",
    "assistant-pacer",
    "pacer-agent-session",
    "pacer-classify",
    "pacer-design",
    "pacer-dev",
    "pacer-endpoints",
    "pacer-exec-direct",
    "pacer-exec-orca",
    "pacer-notify",
    "pacer-planners",
    "pacer-remote-caller",
    "pacer-ssh",
    "pacer-usage",
];

fn fixtures() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/m3-n6/plugin-list.json");
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn sandbox(strategy: &str) -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(strategy.to_owned());
    Sandbox::new(opts)
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn failure(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_ne!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()
}

fn list(sb: &Sandbox, service: &Service) -> Vec<Value> {
    ok(sb, service, "plugin.list", json!({}))["plugins"]
        .as_array()
        .cloned()
        .unwrap()
}

fn row(sb: &Sandbox, service: &Service, id: &str) -> Value {
    list(sb, service)
        .into_iter()
        .find(|r| r["id"] == id)
        .unwrap_or(Value::Null)
}

fn folder(sb: &Sandbox, id: &str, manifest: &Value) {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn read_strategy(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap()
}

/// Every scenario the TypeScript core was asked about answers the same list here: ids, order,
/// states, grants, manifests and the `bundled` flag. Only the recorded divergence differs, and only
/// for a row that runs a process (none does for a built-in), so the lists are equal as they are.
#[test]
fn plugin_list_matches_the_typescript_core_for_every_scenario() {
    let fixtures = fixtures();
    let scenarios = fixtures.as_object().unwrap();
    assert_eq!(scenarios.len(), 11);
    for (name, scenario) in scenarios {
        let mut sb = sandbox(scenario["strategy"].as_str().unwrap());
        let home = sb.home();
        let at_home = |text: &str| text.replace("$HOME", &home.display().to_string());
        for (path, content) in scenario["files"].as_object().unwrap() {
            let file = home.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let content = content.as_str().unwrap();
            fs::write(&file, content).unwrap();
            if content.starts_with("#!") {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        for (id, manifest) in scenario["folders"].as_object().unwrap() {
            folder(&sb, id, manifest);
        }
        let unreadable = scenario["unreadable"].as_array().unwrap();
        for id in unreadable {
            let dir = sb.pacer_home().join("plugins").join(id.as_str().unwrap());
            fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
        }
        for (key, value) in scenario["env"].as_object().unwrap() {
            sb.set_env(key, &at_home(value.as_str().unwrap()));
        }
        let service = sb.serve_ready();
        let got = list(&sb, &service);
        let expected = scenario["list"]["plugins"].as_array().unwrap();
        assert_eq!(
            got.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
            expected.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
            "{name}: ids"
        );
        for (got, expected) in got.iter().zip(expected) {
            assert_eq!(got, expected, "{name}: {}", expected["id"]);
        }
        for id in unreadable {
            let dir = sb.pacer_home().join("plugins").join(id.as_str().unwrap());
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

#[test]
fn a_fresh_home_lists_fourteen_bundled_rows_and_only_the_design_plugin_is_off() {
    let sb = sandbox(STRATEGY);
    let service = sb.serve_ready();
    let rows = list(&sb, &service);
    assert_eq!(
        rows.iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        IDS
    );
    for r in &rows {
        assert_eq!(r["bundled"], true, "{r}");
        assert_eq!(r["pid"], Value::Null, "{r}");
        let off = r["id"] == "pacer-design" || r["id"] == "assistant-pacer";
        assert_eq!(r["enabled"], !off, "{r}");
    }
}

#[test]
fn disable_and_enable_switch_a_bundled_plugin_through_plugins_disabled() {
    let sb = sandbox(STRATEGY);
    let service = sb.serve_ready();
    let out = ok(
        &sb,
        &service,
        "plugin.disable",
        json!({"id": "pacer-usage"}),
    );
    assert_eq!(out["state"], "disabled", "{out}");
    assert_eq!(row(&sb, &service, "pacer-usage")["state"], "disabled");
    assert!(
        read_strategy(&sb).contains("pacer-usage"),
        "{}",
        read_strategy(&sb)
    );
    // Other rows are unaffected.
    assert_eq!(row(&sb, &service, "pacer-planners")["state"], "idle");
    let out = ok(&sb, &service, "plugin.enable", json!({"id": "pacer-usage"}));
    assert_eq!(out["state"], "idle", "{out}");
    assert_eq!(row(&sb, &service, "pacer-usage")["state"], "idle");
    // A bundled plugin is covered by its manifest: enabling it writes no grant.
    assert!(
        !read_strategy(&sb).contains("installed"),
        "{}",
        read_strategy(&sb)
    );
}

#[test]
fn the_off_by_default_plugin_is_turned_on_with_its_canvas_kind_not_plugin_enable() {
    let sb = sandbox(STRATEGY);
    let service = sb.serve_ready();
    let err = failure(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": "pacer-design"}),
    );
    assert!(
        err.to_string()
            .contains("turned on with the canvas kind it serves"),
        "{err}"
    );
    assert_eq!(row(&sb, &service, "pacer-design")["state"], "disabled");
    // plugin.disable keeps it off and plugin.remove refuses every bundled id.
    let out = ok(
        &sb,
        &service,
        "plugin.disable",
        json!({"id": "pacer-design"}),
    );
    assert_eq!(out["state"], "disabled");
    let err = failure(
        &sb,
        &service,
        "plugin.remove",
        json!({"id": "pacer-design"}),
    );
    assert!(
        err.to_string()
            .contains("bundled with pacer and cannot be removed"),
        "{err}"
    );
}

#[test]
fn a_folder_that_uses_a_bundled_id_is_not_listed_and_is_logged_once() {
    let sb = sandbox(STRATEGY);
    folder(
        &sb,
        "pacer-usage",
        &json!({"id": "pacer-usage", "version": "9.9.9", "publisher": "fixture", "host": ">=1.0.0",
            "tier": "free", "reentrant": false, "entry": "run.sh",
            "capabilities": [{"name": "log"}], "contributes": {"mcpTools": []}}),
    );
    let service = sb.serve_ready();
    for _ in 0..3 {
        let rows = list(&sb, &service);
        assert_eq!(rows.iter().filter(|r| r["id"] == "pacer-usage").count(), 1);
        assert_eq!(row(&sb, &service, "pacer-usage")["version"], "0.2.0");
    }
    let log = fs::read_to_string(sb.pacer_home().join("logs/plugins/pacer-usage.log")).unwrap();
    assert_eq!(
        log.matches("installed folder shadows the bundled plugin pacer-usage")
            .count(),
        1,
        "{log}"
    );
}

#[test]
fn doctor_pings_an_on_built_in_and_reports_a_disabled_one() {
    let sb = sandbox(STRATEGY);
    let service = sb.serve_ready();
    let report =
        ok(&sb, &service, "plugin.doctor", json!({"id": "pacer-usage"}))["reports"][0].clone();
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["state"], "idle");
    assert_eq!(report["pid"], Value::Null);
    ok(
        &sb,
        &service,
        "plugin.disable",
        json!({"id": "pacer-usage"}),
    );
    let report =
        ok(&sb, &service, "plugin.doctor", json!({"id": "pacer-usage"}))["reports"][0].clone();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["state"], "disabled");
}

#[test]
fn the_never_enabled_design_plugin_is_in_no_tool_list() {
    let sb = sandbox(STRATEGY);
    let service = sb.serve_ready();
    let listed = ok(&sb, &service, "plugin.tool.list", json!({}));
    let plugins = listed["plugins"].as_array().unwrap();
    assert!(
        plugins.iter().all(|p| p["id"] != "pacer-design"),
        "{listed}"
    );
}

#[test]
fn route_goal_fails_with_plugin_unavailable_while_pacer_classify_is_off() {
    let sb = sandbox(STRATEGY);
    let service = sb.serve_ready();
    let on = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "fix the failing test"}),
    );
    assert!(on.get("ranked").is_some(), "{on}");
    ok(
        &sb,
        &service,
        "plugin.disable",
        json!({"id": "pacer-classify"}),
    );
    let reply = sb.http(
        &service,
        "routing.route",
        json!({"goal": "fix the failing test"}),
    );
    assert_eq!(reply.status, 503, "{}", reply.body);
    let body = reply.json();
    assert_eq!(body["error"]["code"], "plugin_unavailable", "{body}");
    assert_eq!(
        body["error"]["message"], "no enabled plugin provides classifier rules",
        "{body}"
    );
    // A call with a kind needs no classifier, as in TypeScript.
    ok(&sb, &service, "routing.route", json!({"kind": "debug"}));
}
