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
/// `slow` (never answers an install or plan), `stubborn` (stops reading stdin during an install), `slowpreview`, `escape` (a destination outside the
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
      [ "$mode" = symlink ] && ask capability.fs.read "{\"path\":\"$folder/link/secret.md\"}"
      change=create; [ -f "$path" ] && change=unchanged
      reply "$id" "{\"files\":[\"$path\"],\"changes\":[{\"path\":\"$path\",\"change\":\"$change\"}],\"undo\":\"pacer uninstall $key\",\"detail\":\"fixture detail\"}";;
    *'"method":"planner.install"'*|*'"method":"planner.plan"'*)
      [ "$mode" = slow ] && continue
      # Never reads its stdin again, so only a signal from the host ends it.
      if [ "$mode" = stubborn ]; then while :; do sleep 1; done; fi
      if [ "$mode" = fail ]; then
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"fixture failure","data":{"code":"plugin_unavailable"}}}\n' "$id"
        continue
      fi
      folder=$(field folder); key=$(field plannerKey); now=$(num installedAt); [ -n "$now" ] || now=$(num now)
      argv=$(printf '%s' "$line" | sed -n 's/.*"pacerArgv":\(\[[^]]*\]\).*/\1/p' | head -1)
      path="$folder/ext.md"
      [ "$mode" = escape ] && path="$HOME/outside.md"
      ask capability.fs.read "{\"path\":\"$folder/ext.md\"}"
      ask capability.fs.list "{\"dir\":\"$folder/agents\",\"glob\":\"*.md\"}"
      h=$(printf 'external planner\n' | sum)
      planner="$key"; [ "$mode" = badrecord ] && planner=somebody-else
      record="{\"planner\":\"$planner\",\"installedAt\":$now,\"pacerArgv\":$argv,\"folder\":\"$folder\"$(mcp)$(acct),\"files\":[{\"path\":\"$path\",\"action\":\"created\",\"undo\":[],\"afterHash\":\"$h\"}],\"commands\":[],\"notes\":[]}"
      before=null; bmode=""
      if [ -f "$path" ]; then before="\"external planner\\n\""; bmode=",\"beforeMode\":384"; fi
      reply "$id" "{\"schema\":1,\"record\":$record,\"files\":[{\"path\":\"$path\",\"before\":$before$bmode,\"after\":\"external planner\\n\"}],\"touched\":[\"$path\"],\"notes\":[]}";;
    *'"method":"planner.detect"'*)
      [ "$mode" = slowdetect ] && continue
      agent=$(field agent); path=$(printf '%s' "$line" | sed -n 's/.*"binary":{[^}]*"path":"\([^"]*\)".*/\1/p' | head -1)
      probe=$(printf '%s' "$line" | sed -n 's/.*"probe":\(.*\)}}$/\1/p')
      version=null
      if [ -n "$probe" ]; then
        ask capability.process.spawn "$probe"
        v=$(tail -1 ans.txt | sed -n 's/.*"stdout":"[^0-9"]*\([0-9][0-9.]*\).*/\1/p')
        [ -n "$v" ] && version="\"$v\""
      fi
      if [ -n "$path" ]; then reply "$id" "{\"agent\":\"$agent\",\"found\":true,\"version\":$version,\"path\":\"$path\",\"install_hint\":\"fixture hint\"}"
      else reply "$id" "{\"agent\":\"$agent\",\"found\":false,\"version\":null,\"path\":null,\"install_hint\":\"fixture hint\"}"; fi;;
    *'"method":"planner.check"'*)
      path=$(printf '%s' "$line" | sed -n 's/.*"path":"\([^"]*\)".*/\1/p' | head -1)
      ask capability.fs.read "{\"path\":\"$path\"}"
      if tail -1 ans.txt | grep -q 'external planner'; then ok=true; else ok=false; fi
      reply "$id" "{\"intact\":$ok,\"files\":[{\"path\":\"$path\",\"intact\":$ok}]}";;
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
    install_with(sb, mode, write_scope, true)
}

fn install_with(sb: &Sandbox, mode: &str, write_scope: bool, spawn: bool) -> PathBuf {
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
    if spawn {
        caps.push(json!({"name": "process.spawn"}));
    }
    if write_scope {
        caps.push(json!({"name": "fs.write", "scopes": scopes}));
    }
    let manifest = json!({
        "id": "fx-planner", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh", "capabilities": caps,
        "contributes": {"planner": {"agents": ["claude-code", "codex", "cursor", "opencode"]}}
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
    let (_, error) = refused(&sb, &service, "agent.connect", params.clone());
    assert_eq!(error["code"], "plugin_timeout", "{error}");
    assert!(!ext(&sb).exists() && !manifest_text(&sb).contains("ext.md"));
    assert!(
        plugin.join("cancel.txt").exists(),
        "the plugin was not cancelled"
    );

    fs::write(plugin.join("mode"), "slowpreview").unwrap();
    let (_, error) = refused(&sb, &service, "agent.preview", cursor());
    assert_eq!(error["code"], "plugin_timeout", "{error}");

    // As in TypeScript a timeout cancels the call and leaves the plugin's own process up (it is
    // a worker, not a per-call child): the next call is served by the same process.
    let pid = fs::read_to_string(plugin.join("pid.txt")).unwrap();
    fs::write(plugin.join("mode"), "ok").unwrap();
    ok(&sb, &service, "agent.connect", params);
    assert_eq!(fs::read_to_string(plugin.join("pid.txt")).unwrap(), pid);
    assert_eq!(fs::read_to_string(ext(&sb)).unwrap(), "external planner\n");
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

fn row<'a>(rows: &'a Value, agent: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent"] == agent)
        .unwrap_or_else(|| panic!("no row for {agent}: {rows}"))
}

/// `planner.detect`: with the bundle off the provider fills the picker rows, probing the version
/// through the one command the host admits; none installed is the TypeScript error; a silent
/// plugin times out with the person's wording.
#[test]
fn the_provider_detects_agents_when_the_bundle_is_off() {
    let mut sb = sandbox(&off());
    sb.set_env("PACER_TEST_SEAM_PLANNER_DEADLINE_MS", "1500");
    sb.stub_script("claude", "#!/bin/sh\necho 'claude 9.8.7 (stub)'\n");
    let plugin = install(&sb, "ok", true);
    let service = sb.serve_ready();
    let (_, error) = refused(&sb, &service, "agent.detect", json!({}));
    assert_eq!(error["code"], "plugin_unavailable", "{error}");
    assert_eq!(
        error["message"], "planner detection plugin unavailable",
        "{error}"
    );
    enable(&sb, &service);

    fs::write(plugin.join("mode"), "slowdetect").unwrap();
    let (_, error) = refused(&sb, &service, "agent.detect", json!({}));
    assert_eq!(error["code"], "plugin_timeout", "{error}");
    assert_eq!(
        error["message"], "Detecting Claude Code timed out",
        "{error}"
    );

    fs::write(plugin.join("mode"), "ok").unwrap();
    let rows = ok(&sb, &service, "agent.detect", json!({}));
    let claude = row(&rows, "claude-code");
    assert_eq!(claude["found"], true, "{rows}");
    assert_eq!(claude["version"], "9.8.7", "{rows}");
    assert_eq!(claude["install_hint"], "fixture hint", "{rows}");
    // The agent CLIs of this sandbox are stubs that fail: found, with no version.
    assert_eq!(row(&rows, "codex")["version"], Value::Null, "{rows}");
    assert_eq!(
        row(&rows, "codex")["install_hint"],
        "fixture hint",
        "{rows}"
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// With the bundle on, the compiled-in planners detect and the provider is never started.
#[test]
fn the_bundle_detects_agents_first() {
    let sb = sandbox(STRATEGY);
    let plugin = install(&sb, "ok", true);
    let service = sb.serve_ready();
    enable(&sb, &service);
    let rows = ok(&sb, &service, "agent.detect", json!({}));
    assert_ne!(row(&rows, "claude-code")["install_hint"], "fixture hint");
    assert!(!plugin.join("pid.txt").exists(), "the plugin started");
}

fn doctor_check(report: &Value, name: &str) -> Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("no check {name}: {}", report["checks"]))
}

/// `planner.check`: the doctor's `Planner check cursor` row is the provider's own report on the
/// record's files, intact or not.
#[test]
fn the_doctor_asks_the_provider_whether_its_files_are_intact() {
    let sb = sandbox(&off());
    install(&sb, "ok", true);
    let service = sb.serve_ready();
    enable(&sb, &service);
    ok(
        &sb,
        &service,
        "agent.connect",
        connect_params(&sb, &service),
    );
    let report = ok(&sb, &service, "doctor.run", json!({}));
    let check = doctor_check(&report, "Planner check cursor");
    assert_eq!(check["level"], "ok", "{check}");
    assert_eq!(check["detail"], "planner reports files intact", "{check}");

    fs::write(ext(&sb), "edited by the person\n").unwrap();
    let report = ok(&sb, &service, "doctor.run", json!({}));
    let check = doctor_check(&report, "Planner check cursor");
    assert_eq!(check["level"], "warn", "{check}");
    assert_eq!(
        check["detail"], "planner reports missing or changed files",
        "{check}"
    );
    assert_eq!(
        fs::read_to_string(ext(&sb)).unwrap(),
        "edited by the person\n"
    );

    // The provider goes away: the TypeScript wording, as a warning that nothing was verified.
    ok(&sb, &service, "plugin.disable", json!({"id": "fx-planner"}));
    let report = ok(&sb, &service, "doctor.run", json!({}));
    let check = doctor_check(&report, "Planner check cursor");
    assert_eq!(check["level"], "warn", "{check}");
    assert_eq!(
        check["detail"], "planner check plugin unavailable",
        "{check}"
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// With the core on there is no serving host, so what only a plugin host can do goes to the
/// TypeScript core, which runs the provider: the native door neither refuses nor does less. The
/// operations are not answered natively (`PACER_DEBUG_NATIVE` logs each native one), unlike with
/// the bundle on.
#[test]
fn with_the_core_on_and_the_bundle_off_provider_operations_go_to_the_core() {
    let native = |strategy: String| -> Vec<String> {
        let mut sb = Sandbox::new(Opts {
            strategy_yaml: Some(strategy),
            ..Opts::core_on()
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
        sb.set_env("PACER_DEBUG_NATIVE", "1");
        install(&sb, "ok", true);
        let service = sb.serve_ready();
        for (op, params) in [
            ("agent.detect", json!({})),
            ("agent.preview", cursor()),
            ("agent.connect", json!({"agent": "cursor", "consent": true})),
            (
                "config.set",
                json!({"key": "planner", "value": "cursor", "integrations": "install"}),
            ),
        ] {
            let _ = sb.http(&service, op, params);
        }
        sb.stderr_lines()
            .into_iter()
            .filter(|line| line.starts_with("native "))
            .collect()
    };
    let with_bundle = native(STRATEGY.to_owned());
    assert!(
        with_bundle.iter().any(|l| l == "native agent.detect"),
        "{with_bundle:?}"
    );
    let without = native(off());
    // (`agent.preview` and `agent.connect` are admitted natively and hand their effects to the
    // core, which owns the plugin host.)
    for op in ["agent.detect", "config.set"] {
        assert!(
            !without.iter().any(|l| l == &format!("native {op}")),
            "{op} was answered natively with no plugin host: {without:?}"
        );
    }
}

/// A record whose files lie outside its folder is refused by the check policy before any planner
/// reads them, bundle or plugin alike (`planner check path outside selected file policy`).
#[test]
fn the_check_policy_refuses_files_outside_the_records_folder() {
    let sb = sandbox(STRATEGY);
    let outside = sb.home().join("elsewhere/AGENTS.md");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, "x\n").unwrap();
    let record = json!({"version": 1, "planners": {"codex": {
        "planner": "codex", "installedAt": 1, "pacerArgv": ["pacer"],
        "files": [{"path": outside, "action": "created", "undo": []}]
    }}});
    fs::write(
        sb.pacer_home().join("install-manifest.json"),
        record.to_string(),
    )
    .unwrap();
    let service = sb.serve_ready();
    let report = ok(&sb, &service, "doctor.run", json!({}));
    let check = doctor_check(&report, "Planner check codex");
    assert_eq!(check["level"], "warn", "{check}");
    assert_eq!(
        check["detail"], "planner check path outside selected file policy",
        "{check}"
    );
}

/// A plugin that reads through a symlinked folder inside its lease is refused by the host (the
/// file layer never follows links); nothing behind the link is returned.
#[test]
fn a_symlinked_source_is_refused_to_the_plugin() {
    let sb = sandbox(&off());
    let plugin = install(&sb, "symlink", true);
    let outside = sb.home().join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.md"), "do not read\n").unwrap();
    fs::create_dir_all(sb.home().join(".cursor")).unwrap();
    std::os::unix::fs::symlink(&outside, sb.home().join(".cursor/link")).unwrap();
    let service = sb.serve_ready();
    enable(&sb, &service);
    let _ = sb.http(&service, "agent.preview", cursor());
    let asked = answers(&plugin);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0]["error"].is_object(), "{asked:?}");
    assert!(!asked[0].to_string().contains("do not read"), "{asked:?}");
}

fn cli_sandbox(strategy: &str) -> Sandbox {
    sandbox(strategy)
}

fn doctor_cli(sb: &Sandbox) -> Value {
    let out = sb.cli(&["doctor", "--json"]);
    let checks: Value =
        serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    json!({ "checks": checks })
}

fn seed_record(sb: &Sandbox, text: &str) -> PathBuf {
    let path = sb.home().join(".codex/AGENTS.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    let hash = {
        use std::io::Write;
        let mut child = std::process::Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap()[..64].to_owned()
    };
    let record = json!({"version": 1, "planners": {"codex": {
        "planner": "codex", "installedAt": 1, "pacerArgv": ["pacer"],
        "folder": sb.home().join(".codex"),
        "files": [{"path": path, "action": "created", "undo": [], "afterHash": hash}]
    }}});
    fs::write(
        sb.pacer_home().join("install-manifest.json"),
        record.to_string(),
    )
    .unwrap();
    path
}

/// Grants the provider as a person would (`plugin.enable`), then stops the service: what stays
/// is the config on disk, which the CLI reads in its own process.
fn granted(sb: &Sandbox) {
    let service = sb.serve_ready();
    enable(sb, &service);
    drop(service);
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// No process of the provider outlives the CLI that started it.
fn assert_plugin_gone(plugin: &std::path::Path) {
    let pid = fs::read_to_string(plugin.join("pid.txt")).expect("the provider never ran");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while alive(&pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!alive(&pid), "provider process {pid} outlived the CLI");
}

/// With the bundle off and an enabled provider, the CLI runs the provider in its own process, as
/// TypeScript's CLI does: `install`, the doctor's `Planner check` row, `integrations refresh`
/// and `uninstall` are all the provider's; the provider's child never outlives a verb.
#[test]
fn the_cli_runs_the_enabled_provider_when_the_bundle_is_off() {
    let sb = cli_sandbox(&off());
    let plugin = install(&sb, "ok", true);
    granted(&sb);

    let out = sb.cli(&["install", "cursor"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(fs::read_to_string(ext(&sb)).unwrap(), "external planner\n");
    assert!(manifest_text(&sb).contains("cursor"));
    assert_plugin_gone(&plugin);

    let check = doctor_check(&doctor_cli(&sb), "Planner check cursor");
    assert_eq!(check["level"], "ok", "{check}");
    assert_eq!(check["detail"], "planner reports files intact", "{check}");
    assert_plugin_gone(&plugin);

    fs::remove_file(plugin.join("ans.txt")).ok();
    let refresh = sb.cli(&["integrations", "refresh"]);
    assert_eq!(refresh.code, 0, "{refresh:?}");
    assert!(
        !answers(&plugin).is_empty(),
        "refresh never asked the provider: {refresh:?}"
    );
    assert_plugin_gone(&plugin);

    let out = sb.cli(&["uninstall", "cursor"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!ext(&sb).exists(), "{out:?}");
    assert_plugin_gone(&plugin);
}

/// `setup` connects the agent through the provider too.
#[test]
fn cli_setup_connects_through_the_provider_when_the_bundle_is_off() {
    let sb = cli_sandbox(&off());
    let plugin = install(&sb, "ok", true);
    granted(&sb);
    let out = sb.cli(&[
        "setup",
        "--planner",
        "claude-code",
        "--agents",
        "claude-code",
        "--json",
        "--no-dashboard",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(manifest_text(&sb).contains("claude-code"), "{out:?}");
    assert!(sb.home().join(".claude/ext.md").exists(), "{out:?}");
    assert_plugin_gone(&plugin);
}

/// A provider that is installed but not enabled (no grant) is none: the CLI answers as
/// TypeScript does with no provider, writes nothing, and the doctor row says so.
#[test]
fn the_cli_refuses_as_typescript_does_when_no_provider_is_enabled() {
    let sb = cli_sandbox(&off());
    let plugin = install(&sb, "ok", true);
    let out = sb.cli(&["install", "cursor"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr.contains("planner plugin unavailable: cursor"),
        "{out:?}"
    );
    assert!(!sb.home().join(".cursor").exists(), "{out:?}");
    assert!(!plugin.join("pid.txt").exists(), "the plugin started");

    let path = seed_record(&sb, "pacer\n");
    let check = doctor_check(&doctor_cli(&sb), "Planner check codex");
    assert_eq!(check["level"], "warn", "{check}");
    assert_eq!(
        check["detail"], "planner check plugin unavailable",
        "{check}"
    );
    let refresh = sb.cli(&["integrations", "refresh"]);
    assert_eq!(fs::read_to_string(&path).unwrap(), "pacer\n", "{refresh:?}");
    assert!(!sb.home().join(".codex/skills").exists(), "{refresh:?}");
    let out = sb.cli(&["uninstall", "codex"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!path.exists(), "{out:?}");

    // With the bundle on the same command installs the compiled-in layout.
    let on = cli_sandbox(STRATEGY);
    let out = on.cli(&["install", "cursor"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(on.home().join(".cursor").exists(), "{out:?}");
}

/// The doctor row with the bundle on is the bundle's own, as before.
#[test]
fn the_cli_doctor_has_the_planner_check_row_with_the_bundle_on() {
    let sb = cli_sandbox(STRATEGY);
    let path = seed_record(&sb, "pacer\n");
    let check = doctor_check(&doctor_cli(&sb), "Planner check codex");
    assert_eq!(check["level"], "ok", "{check}");
    assert_eq!(check["detail"], "planner reports files intact", "{check}");
    fs::write(&path, "changed\n").unwrap();
    let check = doctor_check(&doctor_cli(&sb), "Planner check codex");
    assert_eq!(check["level"], "warn", "{check}");
}

/// The doctor row is the provider's own report when a file it installed was edited.
#[test]
fn the_cli_doctor_reports_a_provider_file_that_changed() {
    let sb = cli_sandbox(&off());
    let plugin = install(&sb, "ok", true);
    granted(&sb);
    assert_eq!(sb.cli(&["install", "cursor"]).code, 0);
    fs::write(ext(&sb), "edited by the person\n").unwrap();
    let check = doctor_check(&doctor_cli(&sb), "Planner check cursor");
    assert_eq!(check["level"], "warn", "{check}");
    assert_eq!(
        check["detail"], "planner reports missing or changed files",
        "{check}"
    );
    assert_plugin_gone(&plugin);
}

/// The CLI verbs are native whatever the core: with the core on and the bundle off, the same
/// provider runs in the CLI process and no plugin child outlives it. The grant is the one a
/// core-off sandbox wrote to `strategy.yaml`, because core-on plugin ops need the core.
#[test]
fn the_cli_runs_the_provider_with_the_core_on_too() {
    let first = cli_sandbox(&off());
    install(&first, "ok", true);
    granted(&first);
    let strategy = fs::read_to_string(first.pacer_home().join("strategy.yaml")).unwrap();
    assert!(strategy.contains("fx-planner"), "{strategy}");

    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy),
        ..Opts::core_on()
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
    let plugin = install(&sb, "ok", true);
    let out = sb.cli(&["install", "cursor"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(fs::read_to_string(ext(&sb)).unwrap(), "external planner\n");
    assert_plugin_gone(&plugin);
    let check = doctor_check(&doctor_cli(&sb), "Planner check cursor");
    assert_eq!(check["level"], "ok", "{check}");
    let out = sb.cli(&["uninstall", "cursor"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!ext(&sb).exists(), "{out:?}");
    assert_plugin_gone(&plugin);
}

/// A signal or a panic that ends the CLI mid-call still stops the provider: the host shuts its
/// children down before the process leaves (TypeScript's CLI does not; this is stricter).
#[test]
fn a_sigterm_mid_call_leaves_no_provider_process() {
    let sb = cli_sandbox(&off());
    let plugin = install(&sb, "stubborn", true);
    granted(&sb);
    let mut cli = sb.terminal_cli(&["install", "cursor"], std::process::Stdio::null());
    let started = std::time::Instant::now();
    while !plugin.join("pid.txt").exists() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the provider never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let pid = fs::read_to_string(plugin.join("pid.txt")).unwrap();
    assert!(alive(&pid), "the provider should be mid-call");
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &cli.pid().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    assert_eq!(
        cli.wait(std::time::Duration::from_secs(15)),
        Some(143),
        "the CLI did not end on SIGTERM"
    );
    assert_plugin_gone(&plugin);
    assert!(!ext(&sb).exists());
}

/// A provider that is installed but not granted is refused as TypeScript refuses it and is never
/// started, by any CLI verb or the doctor row.
#[test]
fn the_cli_never_starts_a_provider_without_its_grant() {
    let sb = cli_sandbox(&off());
    let plugin = install(&sb, "ok", true);
    let out = sb.cli(&["install", "cursor"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr.contains("planner plugin unavailable: cursor"),
        "{out:?}"
    );
    seed_record(&sb, "pacer\n");
    let check = doctor_check(&doctor_cli(&sb), "Planner check codex");
    assert_eq!(
        check["detail"], "planner check plugin unavailable",
        "{check}"
    );
    sb.cli(&["integrations", "refresh"]);
    sb.cli(&["uninstall", "cursor"]);
    assert!(!plugin.join("pid.txt").exists(), "the provider started");
    assert!(!sb.home().join(".cursor").exists());
}
