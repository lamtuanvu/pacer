#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A14: an external `planner` plugin prepares the connect, preview and uninstall natively with
//! the core off. The provider is a `/bin/sh` program in the sandbox's own `PACER_HOME`; the
//! agent folder is the sandbox HOME's `.cursor`. Nothing here touches an installed plugin or the
//! real home.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  cursor: {kind: cursor, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const BUNDLE_OFF: &str = "plugins:\n  disabled: [pacer-planners]\n";

/// A planner provider for `cursor`. `mode` (a file beside it) picks the behaviour: `ok`, `fail`,
/// `slow` (never answers an install or plan), `slowpreview`, `escape` (a destination outside the
/// lease), `badrecord` (a record that changed the captured identity). Every answer the host gave
/// a request of the plugin is appended to `ans.txt`; a `$/cancel` to `cancel.txt`.
const SCRIPT: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
field() { printf '%s' "$line" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" | head -1; }
num() { printf '%s' "$line" | sed -n "s/.*\"$1\":\([0-9][0-9]*\).*/\1/p" | head -1; }
mcp() { v=$(printf '%s' "$line" | sed -n 's/.*"mcp":\(true\|false\).*/\1/p' | head -1); [ -n "$v" ] && printf ',"mcp":%s' "$v"; }
acct() { v=$(field plannerAccount); [ -n "$v" ] && printf ',"account":"%s"' "$v"; }
sum() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }
ask() {
  printf '{"jsonrpc":"2.0","id":9%s,"method":"%s","params":%s}\n' "$id" "$1" "$2"
  IFS= read -r answer
  printf '%s\n' "$answer" >> ans.txt
}
echo $$ > pid.txt
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  mode=$(cat mode 2>/dev/null)
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"planner\"],\"features\":[\"plannerInstallTransactions\"]}";;
    *'"method":"planner.preview"'*)
      [ "$mode" = slowpreview ] && continue
      folder=$(field folder); key=$(field plannerKey); path="$folder/ext.md"
      change=create; [ -f "$path" ] && change=unchanged
      reply "$id" "{\"files\":[\"$path\"],\"changes\":[{\"path\":\"$path\",\"change\":\"$change\"}],\"undo\":\"pacer uninstall $key\",\"detail\":\"fixture detail\"}";;
    *'"method":"planner.install"'*|*'"method":"planner.plan"'*)
      [ "$mode" = slow ] && continue
      if [ "$mode" = fail ]; then
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"fixture failure","data":{"code":"plugin_unavailable"}}}\n' "$id"
        continue
      fi
      folder=$(field folder); key=$(field plannerKey); now=$(num now)
      argv=$(printf '%s' "$line" | sed -n 's/.*"pacerArgv":\(\[[^]]*\]\).*/\1/p' | head -1)
      path="$folder/ext.md"
      [ "$mode" = escape ] && path="$HOME/outside.md"
      ask capability.fs.read "{\"path\":\"$folder/ext.md\"}"
      ask capability.fs.list "{\"dir\":\"$folder/agents\",\"glob\":\"*.md\"}"
      h=$(printf 'external planner\n' | sum)
      planner="$key"; [ "$mode" = badrecord ] && planner=somebody-else
      record="{\"planner\":\"$planner\",\"installedAt\":$now,\"pacerArgv\":$argv,\"folder\":\"$folder\"$(mcp)$(acct),\"files\":[{\"path\":\"$path\",\"action\":\"created\",\"undo\":[],\"afterHash\":\"$h\"}],\"commands\":[],\"notes\":[]}"
      reply "$id" "{\"schema\":1,\"record\":$record,\"files\":[{\"path\":\"$path\",\"before\":null,\"after\":\"external planner\\n\"}],\"touched\":[\"$path\"],\"notes\":[]}";;
    *'"method":"planner.uninstall"'*)
      folder=$(field folder); key=$(field plannerKey); installed=$(num installedAt)
      argv=$(printf '%s' "$line" | sed -n 's/.*"pacerArgv":\(\[[^]]*\]\).*/\1/p' | head -1)
      path="$folder/ext.md"
      h=$(printf 'external planner\n' | sum)
      record="{\"planner\":\"$key\",\"installedAt\":$installed,\"pacerArgv\":$argv,\"folder\":\"$folder\"$(mcp)$(acct),\"files\":[{\"path\":\"$path\",\"action\":\"created\",\"undo\":[],\"afterHash\":\"$h\"}],\"commands\":[],\"notes\":[]}"
      reply "$id" "{\"schema\":1,\"record\":$record,\"files\":[{\"path\":\"$path\",\"before\":\"external planner\\n\",\"after\":null,\"beforeMode\":384}],\"touched\":[\"$path\"],\"notes\":[],\"uninstallReport\":{\"planner\":\"$key\",\"restored\":[],\"removed\":[\"$path\"],\"reverted\":[],\"notes\":[\"fixture removed it\"]}}";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox(strategy: &str) -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy.into()),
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

fn off() -> String {
    format!("{STRATEGY}{BUNDLE_OFF}")
}

/// The provider folder; `write_scope` false leaves `fs.write` out of its manifest.
fn install(sb: &Sandbox, mode: &str, write_scope: bool) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join("fx-planner");
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let scopes = json!(["${ACCOUNT_HOME}/**", "${HOME}/**"]);
    let mut caps = vec![
        json!({"name": "log"}),
        json!({"name": "fs.read", "scopes": scopes}),
    ];
    if write_scope {
        caps.push(json!({"name": "fs.write", "scopes": scopes}));
    }
    let manifest = json!({
        "id": "fx-planner", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh", "capabilities": caps,
        "contributes": {"planner": {"agents": ["cursor"]}}
    });
    let file = dir.join("pacer-plugin.json");
    fs::write(&file, manifest.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(dir.join("run.sh"), SCRIPT).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("mode"), mode).unwrap();
    dir
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// An operation that fails: its status and error object.
fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> (u16, Value) {
    let reply = sb.http(service, op, params);
    assert_ne!(reply.status, 200, "{op} should fail: {}", reply.body);
    (reply.status, reply.json()["error"].clone())
}

fn enable(sb: &Sandbox, service: &Service) {
    ok(
        sb,
        service,
        "plugin.enable",
        json!({"id": "fx-planner", "grant": true}),
    );
}

fn cursor() -> Value {
    json!({"agent": "cursor"})
}

fn connect_params(sb: &Sandbox, service: &Service) -> Value {
    let preview = ok(sb, service, "agent.preview", cursor());
    json!({"agent": "cursor", "consent": true, "preview_revision": preview["revision"]})
}

fn ext(sb: &Sandbox) -> PathBuf {
    sb.home().join(".cursor/ext.md")
}

fn manifest_text(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("install-manifest.json")).unwrap_or_default()
}

fn answers(plugin: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(plugin.join("ans.txt"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// With the bundle off, the provider previews, connects and disconnects; the host asked the
/// plugin's reads of its own lease, and nothing reached the core.
#[test]
fn the_provider_previews_connects_and_disconnects_when_the_bundle_is_off() {
    let sb = sandbox(&off());
    let plugin = install(&sb, "ok", true);
    let service = sb.serve_ready();
    enable(&sb, &service);

    let preview = ok(&sb, &service, "agent.preview", cursor());
    let path = ext(&sb).to_string_lossy().into_owned();
    assert_eq!(preview["files"], json!([path]), "{preview}");
    assert_eq!(preview["changes"][0]["change"], "create", "{preview}");
    assert_eq!(preview["undo"], "pacer uninstall cursor", "{preview}");
    assert_eq!(preview["detail"], "fixture detail", "{preview}");

    let connected = ok(
        &sb,
        &service,
        "agent.connect",
        connect_params(&sb, &service),
    );
    assert_eq!(connected["installed"], json!([path]), "{connected}");
    assert_eq!(fs::read_to_string(ext(&sb)).unwrap(), "external planner\n");
    assert!(
        manifest_text(&sb).contains("ext.md"),
        "{}",
        manifest_text(&sb)
    );
    // The plugin read its own file (missing) and listed a folder that is not there, through the host.
    let asked = answers(&plugin);
    assert_eq!(asked[0]["result"]["missing"], true, "{asked:?}");
    assert_eq!(asked[1]["result"]["files"], json!([]), "{asked:?}");
    // The undo window of the connect is the engine's, as for a compiled-in planner.
    let again = ok(&sb, &service, "agent.preview", cursor());
    assert_eq!(again["changes"][0]["change"], "unchanged", "{again}");
    assert!(again["undoSnapshot"].is_object(), "{again}");

    let removed = ok(&sb, &service, "agent.disconnect", cursor());
    assert_eq!(removed["removed"], json!([path]), "{removed}");
    assert!(!ext(&sb).exists());
    assert!(!manifest_text(&sb).contains("ext.md"));
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// The canonical bundle comes first: with it on, the compiled-in planner serves `cursor` and the
/// plugin is never started.
#[test]
fn the_bundle_is_preferred_and_the_provider_never_starts() {
    let sb = sandbox(STRATEGY);
    let plugin = install(&sb, "ok", true);
    let service = sb.serve_ready();
    enable(&sb, &service);
    let preview = ok(&sb, &service, "agent.preview", cursor());
    let files = preview["files"].to_string();
    assert!(files.contains("skills/pacer/SKILL.md"), "{files}");
    assert!(!files.contains("ext.md"), "{files}");
    ok(
        &sb,
        &service,
        "agent.connect",
        connect_params(&sb, &service),
    );
    assert!(!plugin.join("pid.txt").exists(), "the plugin started");
    assert!(!ext(&sb).exists());
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// `config.set planner` with `integrations: install` installs through the provider too.
#[test]
fn config_set_installs_the_planner_through_the_provider() {
    let sb = sandbox(&off());
    install(&sb, "ok", true);
    let service = sb.serve_ready();
    enable(&sb, &service);
    let body = sb
        .http(
            &service,
            "config.set",
            json!({"key": "planner", "value": "cursor", "integrations": "install"}),
        )
        .json();
    assert_eq!(body["result"]["key"], "planner", "{body}");
    assert_eq!(fs::read_to_string(ext(&sb)).unwrap(), "external planner\n");
    let strategy = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    assert!(strategy.contains("planner: cursor"), "{strategy}");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// A provider that is not granted is not found; one whose manifest lacks a file capability is
/// refused, as TypeScript refuses it.
#[test]
fn a_provider_without_its_grant_or_file_capabilities_is_refused() {
    let sb = sandbox(&off());
    let plugin = install(&sb, "ok", true);
    let service = sb.serve_ready();
    // Not enabled: no grant, so no provider.
    let (_, error) = refused(&sb, &service, "agent.preview", cursor());
    assert_eq!(error["code"], "plugin_unavailable", "{error}");
    assert_eq!(
        error["message"], "planner plugin unavailable: cursor",
        "{error}"
    );
    assert!(!plugin.join("pid.txt").exists());
    // The config change is refused the same way and the strategy keeps its planner.
    let before = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    let body = sb
        .http(
            &service,
            "config.set",
            json!({"key": "planner", "value": "cursor", "integrations": "install"}),
        )
        .json();
    assert_eq!(body["error"]["code"], "plugin_unavailable", "{body}");
    assert_eq!(
        fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap(),
        before
    );

    // Granted, but its manifest never declared `fs.write`.
    install(&sb, "ok", false);
    enable(&sb, &service);
    let params = json!({"agent": "cursor", "consent": true});
    let (_, error) = refused(&sb, &service, "agent.connect", params);
    assert_eq!(error["code"], "capability_denied", "{error}");
    assert_eq!(
        error["message"],
        "planner installation requires declared and granted file capabilities"
    );
    assert!(!ext(&sb).exists());
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// A failing plugin leaves nothing behind; a plugin that never answers is stopped at its deadline
/// (shortened by the test seam; 120 s for an install and 5 s for a preview otherwise).
#[test]
fn a_failing_or_silent_provider_leaves_nothing_behind() {
    let mut sb = sandbox(&off());
    sb.set_env("PACER_TEST_SEAM_PLANNER_DEADLINE_MS", "1500");
    let plugin = install(&sb, "fail", true);
    let service = sb.serve_ready();
    enable(&sb, &service);
    let params = json!({"agent": "cursor", "consent": true});
    let (_, error) = refused(&sb, &service, "agent.connect", params.clone());
    assert_eq!(error["code"], "plugin_unavailable", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("fixture failure"),
        "{error}"
    );
    assert!(!ext(&sb).exists() && !manifest_text(&sb).contains("ext.md"));

    fs::write(plugin.join("mode"), "slow").unwrap();
    let (_, error) = refused(&sb, &service, "agent.connect", params);
    assert_eq!(error["code"], "plugin_timeout", "{error}");
    assert!(!ext(&sb).exists() && !manifest_text(&sb).contains("ext.md"));
    assert!(
        plugin.join("cancel.txt").exists(),
        "the plugin was not cancelled"
    );

    fs::write(plugin.join("mode"), "slowpreview").unwrap();
    let (_, error) = refused(&sb, &service, "agent.preview", cursor());
    assert_eq!(error["code"], "plugin_timeout", "{error}");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// What a plugin prepares is checked against the lease and the captured identity before anything
/// is written.
#[test]
fn a_plan_outside_the_lease_or_with_another_identity_is_refused() {
    let sb = sandbox(&off());
    let plugin = install(&sb, "escape", true);
    let service = sb.serve_ready();
    enable(&sb, &service);
    let params = json!({"agent": "cursor", "consent": true});
    let (_, error) = refused(&sb, &service, "agent.connect", params.clone());
    assert_eq!(error["code"], "capability_denied", "{error}");
    assert_eq!(
        error["message"],
        "planner destination is outside captured file policy"
    );
    assert!(!sb.home().join("outside.md").exists());

    fs::write(plugin.join("mode"), "badrecord").unwrap();
    let (_, error) = refused(&sb, &service, "agent.connect", params);
    assert_eq!(error["code"], "plugin_refused", "{error}");
    assert_eq!(
        error["message"],
        "planner changed captured installation identity"
    );
    assert!(!ext(&sb).exists() && !manifest_text(&sb).contains("somebody-else"));
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// With the bundle off and no provider, `config.set` keeps its fixed refusal.
#[test]
fn with_no_provider_the_config_change_keeps_its_fixed_refusal() {
    let sb = sandbox(&off());
    let service = sb.serve_ready();
    let before = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    let body = sb
        .http(
            &service,
            "config.set",
            json!({"key": "planner", "value": "cursor", "integrations": "install"}),
        )
        .json();
    assert_eq!(body["error"]["code"], "plugin_unavailable", "{body}");
    assert_eq!(
        body["error"]["message"], "planner plugin unavailable: cursor",
        "{body}"
    );
    assert_eq!(
        fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap(),
        before
    );
}
