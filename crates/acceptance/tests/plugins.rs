//! S2.11 scenarios: the external plugin registry and lifecycle inside `pacer serve`, with the
//! TypeScript core off. Fixture plugins are `/bin/sh` programs in the sandbox's own
//! `PACER_HOME`; nothing here touches an installed plugin or the real home.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";

const SCRIPT: &str = r#"#!/bin/sh
mode=$(cat mode 2>/dev/null)
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
echo $$ > pid.txt
env > env.txt
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      pid=$PACER_PLUGIN_ID; proto=$PACER_PLUGIN_PROTOCOL
      [ "$mode" = wrongid ] && pid=somebody-else
      [ "$mode" = major ] && proto=2.0.0
      reply "$id" "{\"id\":\"$pid\",\"version\":\"1.0.0\",\"protocol\":\"$proto\",\"contributes\":[]}";;
    *'"method":"diagnostic.ping"'*)
      [ "$mode" = die-on-ping ] && exit 3
      [ "$mode" = slow-ping ] && continue
      reply "$id" '{}'
      if [ "$mode" = noisy ]; then
        yes 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' | head -c 5000000 >&2
      fi;;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.to_owned());
    Sandbox::new(opts)
}

/// The status timer's first refresh reads usage through the plugin core link (S2.2 removes
/// that); the plugin operations themselves never reach it, which the harness checks.
fn serve(sb: &mut Sandbox) -> Service {
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(90), || !sb.core_skips().is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
    service
}

fn install(sb: &Sandbox, id: &str, mode: &str) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": id, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}], "contributes": {"mcpTools": []}
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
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

fn enable(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(
        sb,
        service,
        "plugin.enable",
        json!({"id": id, "grant": true}),
    )
}

fn row(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(sb, service, "plugin.list", json!({}))["plugins"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id).cloned())
        .unwrap_or(Value::Null)
}

fn doctor(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(sb, service, "plugin.doctor", json!({"id": id}))["reports"][0].clone()
}

fn alive(pid: u64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 1: an enabled plugin is `ready` after a call, and its environment is exactly the fixed set.
#[test]
fn p1_enabled_plugin_is_ready_after_a_call_with_a_sealed_environment() {
    let mut sb = sandbox();
    let dir = install(&sb, "fx-one", "");
    let service = serve(&mut sb);
    assert_eq!(row(&sb, &service, "fx-one")["state"], "needs_grant");
    assert_eq!(enable(&sb, &service, "fx-one")["state"], "idle");
    assert_eq!(row(&sb, &service, "fx-one")["bundled"], false);
    let report = doctor(&sb, &service, "fx-one");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(row(&sb, &service, "fx-one")["state"], "ready");
    let env = fs::read_to_string(dir.join("env.txt")).unwrap();
    let mut names: Vec<&str> = env.lines().filter_map(|l| l.split('=').next()).collect();
    // The shell adds the first four; macOS adds the last to any process that links
    // CoreFoundation, which the gate (`pacer _attempt-exec`) does. None is a pacer secret.
    for shell in ["PWD", "SHLVL", "_", "OLDPWD", "__CF_USER_TEXT_ENCODING"] {
        names.retain(|n| *n != shell);
    }
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "HOME",
            "PACER_HOME",
            "PACER_PLUGIN_ID",
            "PACER_PLUGIN_PROTOCOL",
            "PATH"
        ],
        "{env}"
    );
    assert!(env.contains("PACER_PLUGIN_ID=fx-one"), "{env}");
    assert!(
        env.contains(&format!("PACER_HOME={}", sb.pacer_home().display())),
        "{env}"
    );
}

/// 2: three crashes in a minute make the plugin `failing`; enable starts it again.
#[test]
fn p2_three_crashes_make_a_plugin_failing_until_it_is_enabled_again() {
    let mut sb = sandbox();
    let dir = install(&sb, "fx-die", "die-on-ping");
    let service = serve(&mut sb);
    enable(&sb, &service, "fx-die");
    for n in 1..=3 {
        let report = doctor(&sb, &service, "fx-die");
        assert_eq!(report["ok"], false, "crash {n}: {report}");
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("exited with code 3"),
            "{report}"
        );
    }
    let failing = doctor(&sb, &service, "fx-die");
    assert_eq!(failing["state"], "failing", "{failing}");
    assert_eq!(failing["restarts"], 3);
    assert!(
        failing["error"]
            .as_str()
            .unwrap()
            .contains("exited with code 3"),
        "{failing}"
    );
    fs::write(dir.join("mode"), "").unwrap();
    assert_eq!(enable(&sb, &service, "fx-die")["state"], "idle");
    assert_eq!(doctor(&sb, &service, "fx-die")["ok"], true);
}

/// 3: a handshake with another id or protocol major is refused and no child is left.
#[test]
fn p3_a_refused_handshake_leaves_no_running_child() {
    for (mode, text) in [
        ("wrongid", "does not match the manifest"),
        ("major", "protocol 2.0.0"),
    ] {
        let mut sb = sandbox();
        let dir = install(&sb, "fx-hello", mode);
        let service = serve(&mut sb);
        enable(&sb, &service, "fx-hello");
        let report = doctor(&sb, &service, "fx-hello");
        assert_eq!(report["ok"], false, "{mode}: {report}");
        assert!(
            report["error"].as_str().unwrap().contains(text),
            "{mode}: {report}"
        );
        let row = row(&sb, &service, "fx-hello");
        assert_eq!(row["pid"], Value::Null, "{mode}");
        let pid: u64 = fs::read_to_string(dir.join("pid.txt"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            sb.wait_until(Duration::from_secs(10), || !alive(pid)),
            "{mode}: the refused plugin is still running"
        );
    }
}

/// 4: killing the service with SIGKILL leaves no plugin child.
#[test]
fn p4_a_killed_service_leaves_no_plugin_child() {
    let mut sb = sandbox();
    let dir = install(&sb, "fx-orphan", "");
    let mut service = serve(&mut sb);
    enable(&sb, &service, "fx-orphan");
    assert_eq!(doctor(&sb, &service, "fx-orphan")["ok"], true);
    let pid: u64 = fs::read_to_string(dir.join("pid.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid));
    assert!(service.kill_hard(Duration::from_secs(10)).is_some());
    assert!(
        sb.wait_until(Duration::from_secs(10), || !alive(pid)),
        "the plugin child survived a SIGKILL of the service"
    );
}

/// 5: a call past its deadline gets `$/cancel`; the caller gets `plugin_timeout`.
#[test]
fn p5_a_call_past_its_deadline_cancels_the_plugin() {
    let mut sb = sandbox();
    let dir = install(&sb, "fx-slow", "slow-ping");
    let service = serve(&mut sb);
    enable(&sb, &service, "fx-slow");
    let report = doctor(&sb, &service, "fx-slow");
    assert_eq!(report["ok"], false, "{report}");
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .starts_with("plugin_timeout"),
        "{report}"
    );
    assert!(
        sb.wait_until(Duration::from_secs(10), || dir.join("cancel.txt").exists()),
        "no $/cancel reached the plugin"
    );
}

/// 6: with no service, `plugin.list` reads the manifests from disk and says so.
#[test]
fn p6_list_with_no_service_reads_disk_and_reports_not_running() {
    let sb = sandbox();
    install(&sb, "fx-disk", "");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("plugin.list", json!({}));
    assert!(reply.get("error").is_none(), "{reply}");
    let result = &reply["result"];
    assert_eq!(result["service"], "not running", "{result}");
    assert_eq!(result["plugins"][0]["id"], "fx-disk");
    assert_eq!(result["plugins"][0]["state"], "needs_grant");
    assert_eq!(result["plugins"][0]["pid"], Value::Null);
    assert_eq!(rpc.finish(), Some(0));
}

/// 7: a plugin that writes 5 MB to stderr leaves a log of at most 1 MiB (plus one line).
#[test]
fn p7_the_plugin_log_is_capped_at_one_mebibyte() {
    let mut sb = sandbox();
    install(&sb, "fx-noisy", "noisy");
    let service = serve(&mut sb);
    enable(&sb, &service, "fx-noisy");
    assert_eq!(doctor(&sb, &service, "fx-noisy")["ok"], true);
    let log = sb.pacer_home().join("logs/plugins/fx-noisy.log");
    let size_of = || fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    // The flood is written after the reply: wait until the log stops growing.
    let mut last = 0;
    let settled = sb.wait_until(Duration::from_secs(60), || {
        std::thread::sleep(Duration::from_secs(2));
        let now = size_of();
        let done = now > 0 && now == last;
        last = now;
        done
    });
    assert!(settled, "the log never settled");
    let size = size_of();
    assert!(
        size > 0 && size <= 1024 * 1024 + 8192,
        "log is {size} bytes"
    );
    assert_eq!(
        fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

/// The refusals at load surface in `plugin.list`, and a path-traversing entry never runs.
#[test]
fn p8_unsupported_points_and_escaping_entries_are_refused_in_the_list() {
    let mut sb = sandbox();
    let planner = install(&sb, "fx-planner", "");
    let mut m: Value =
        serde_json::from_slice(&fs::read(planner.join("pacer-plugin.json")).unwrap()).unwrap();
    m["contributes"] = json!({"planner": {}});
    fs::write(planner.join("pacer-plugin.json"), m.to_string()).unwrap();
    let escape = install(&sb, "fx-escape", "");
    let mut m: Value =
        serde_json::from_slice(&fs::read(escape.join("pacer-plugin.json")).unwrap()).unwrap();
    m["entry"] = json!("../fx-planner/run.sh");
    fs::write(escape.join("pacer-plugin.json"), m.to_string()).unwrap();
    let service = serve(&mut sb);
    let planner_row = row(&sb, &service, "fx-planner");
    assert_eq!(planner_row["state"], "refused");
    assert_eq!(planner_row["error"], "not supported in this build: planner");
    let escape_row = row(&sb, &service, "fx-escape");
    assert_eq!(escape_row["state"], "refused");
    assert!(
        escape_row["error"]
            .as_str()
            .unwrap()
            .contains("relative path inside the plugin folder")
    );
    let reply = sb.http(
        &service,
        "plugin.enable",
        json!({"id": "fx-escape", "grant": true}),
    );
    assert_eq!(reply.status, 422, "{}", reply.body);
    assert!(!planner.join("pid.txt").exists() && !escape.join("pid.txt").exists());
}
