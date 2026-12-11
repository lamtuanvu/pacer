#![allow(clippy::unwrap_used)]
//! S6.W10 scenarios: workflows contributed by a plugin from outside the repository, with the
//! TypeScript core off. The fixture plugin is a `/bin/sh` program in the sandbox's own
//! `PACER_HOME` (neutral name `fx-flows`); nothing here touches an installed plugin.
//!
//! 1. A plugin offering one valid and one invalid definition: the valid one lists with origin
//!    `plugin:<id>@<version>`; the invalid one is a diagnostic in the plugin's log and is not
//!    stored.
//! 2. Disabling the plugin disables its definitions; enabling it again lists them enabled.
//! 3. A plugin that fails when asked for definitions does not affect service start-up.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";

const SCRIPT: &str = r#"#!/bin/sh
mode=$(cat mode 2>/dev/null)
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[]}";;
    *'"method":"workflow.definitions"'*)
      [ "$mode" = die ] && exit 3
      after=$(printf '%s' "$line" | grep -o '"after":"[^"]*"' | cut -d'"' -f4)
      reply "$id" "$(cat "page-${after:-0}.json")";;
    *) reply "$id" '{}';;
  esac
done
"#;

const GOOD: &str = "id: fx-flows/good\nversion: 1\nentry: a\nsteps:\n  a:\n    type: agent\n    kind: debug\n    prompt: prompts/do.md\n  done:\n    type: end\nedges:\n  - from: a\n    to: done\n";
const BAD: &str =
    "id: fx-flows/bad\nversion: 1\nentry: ghost\nsteps:\n  a:\n    type: bogus\nedges: []\n";

fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.to_owned());
    let mut sb = Sandbox::new(opts);
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb
}

fn serve(sb: &mut Sandbox) -> Service {
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(90), || !sb.core_skips().is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
    service
}

fn install(sb: &Sandbox, mode: &str) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join("fx-flows");
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": "fx-flows", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}],
        "contributes": {"workflow": {"good": {}, "bad": {}}}
    });
    let write = |name: &str, text: &str, perm: u32| {
        fs::write(dir.join(name), text).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(perm)).unwrap();
    };
    write("pacer-plugin.json", &manifest.to_string(), 0o644);
    write("run.sh", SCRIPT, 0o755);
    write("mode", mode, 0o644);
    let page = |name: &str, version: u32, source: &str, prompts: Value, next: Option<&str>| {
        let mut page = json!({"workflows": [{"name": name, "version": version, "source": source, "prompts": prompts}]});
        if let Some(next) = next {
            page["next"] = json!(next);
        }
        page.to_string()
    };
    write(
        "page-0.json",
        &page("bad", 1, BAD, json!({}), Some("1")),
        0o644,
    );
    write(
        "page-1.json",
        &page(
            "good",
            1,
            GOOD,
            json!({"prompts/do.md": "Do the thing."}),
            None,
        ),
        0o644,
    );
    dir
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn definition(sb: &Sandbox, service: &Service, id: &str) -> Option<Value> {
    ok(sb, service, "workflow.list", json!({}))
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id).cloned())
}

fn log(sb: &Sandbox) -> String {
    let dir = sb.pacer_home().join("logs/plugins");
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| fs::read_to_string(e.path()).ok())
        .collect()
}

/// 1 and 2: the valid definition lists with the plugin's origin, the invalid one is a
/// diagnostic; disabling the plugin disables its definition, enabling lists it enabled.
#[test]
fn w10_1_a_plugins_valid_workflow_lists_and_its_invalid_one_is_a_diagnostic() {
    let mut sb = sandbox();
    install(&sb, "");
    let service = serve(&mut sb);
    // Not granted yet: nothing is paged.
    assert!(definition(&sb, &service, "fx-flows/good").is_none());
    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": "fx-flows", "grant": true}),
    );
    assert!(
        sb.wait_until(Duration::from_secs(30), || {
            definition(&sb, &service, "fx-flows/good").is_some()
        }),
        "the workflow was not synced: {}",
        log(&sb)
    );
    let row = definition(&sb, &service, "fx-flows/good").unwrap();
    assert_eq!(row["origin"], "plugin:fx-flows@1.0.0");
    assert_eq!(row["disabled"], false);
    assert!(definition(&sb, &service, "fx-flows/bad").is_none());
    assert!(log(&sb).contains("invalid workflow 'bad'"), "{}", log(&sb));

    ok(&sb, &service, "plugin.disable", json!({"id": "fx-flows"}));
    assert_eq!(
        definition(&sb, &service, "fx-flows/good").unwrap()["disabled"],
        true
    );

    ok(
        &sb,
        &service,
        "plugin.enable",
        json!({"id": "fx-flows", "grant": true}),
    );
    assert!(sb.wait_until(Duration::from_secs(30), || {
        definition(&sb, &service, "fx-flows/good").is_some_and(|r| r["disabled"] == false)
    }));
}

/// 3: a granted plugin that dies when asked for definitions does not stop the service from
/// starting or answering, and stores nothing.
#[test]
fn w10_2_a_failing_plugin_does_not_affect_start_up() {
    let mut sb = sandbox();
    install(&sb, "die");
    // Granted and enabled before the service starts, so start-up sync pages it.
    let home = sb.pacer_home();
    let strategy = fs::read_to_string(home.join("strategy.yaml")).unwrap();
    fs::write(
        home.join("strategy.yaml"),
        format!(
            "{strategy}plugins:\n  installed:\n    fx-flows:\n      version: 1.0.0\n      capabilities: [log]\n      surfaces: []\n      policy: false\n      workflows: [good, bad]\n"
        ),
    )
    .unwrap();
    let service = serve(&mut sb);
    assert!(
        sb.wait_until(Duration::from_secs(30), || log(&sb)
            .contains("workflow.definitions failed")),
        "start-up sync did not run: {}",
        log(&sb)
    );
    assert!(definition(&sb, &service, "fx-flows/good").is_none());
    let rows = ok(&sb, &service, "workflow.list", json!({}));
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["origin"] == "bundled")
    );
}
