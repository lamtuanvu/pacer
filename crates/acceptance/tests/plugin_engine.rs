//! M3 A3 scenarios: a decision engine that is a plugin (`dispatch.engine: plugin:<id>`) answers
//! `dispatch.preview` and `dispatch.explain` (`via: dispatch`) inside `pacer serve` with the
//! TypeScript core off, through the real `pacer _attempt-exec` gate. The fixture engine is a
//! `/bin/sh` program in the sandbox's own `PACER_HOME`; its `mode` file says what it answers.
//! Nothing here touches an installed plugin or the real home.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";
const ID: &str = "fx-engine";

/// `decision.decide` records the request line and answers by `mode`. A candidate's id is a JSON
/// array in a string; the first one is lifted from the line as it is written.
const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"decision\"]}";;
    *'"method":"decision.decide"'*)
      mode=$(cat mode 2>/dev/null)
      printf '%s\n' "$line" > last.txt
      echo x >> calls.txt
      cid=$(printf '%s' "$line" | grep -o '"id":"\[[^]]*\]"' | head -1 | cut -d: -f2-)
      case "$mode" in
        rank) reply "$id" "{\"state\":\"ranked\",\"choices\":[{\"id\":$cid,\"factors\":[1],\"reason\":\"stub\"}],\"step\":\"stub\",\"skipped\":[]}";;
        unknown) reply "$id" '{"state":"ranked","choices":[{"id":"nope","factors":[],"reason":"x"}],"step":"stub","skipped":[]}';;
        nomatch) reply "$id" '{"state":"no-match","reason":"nothing fits","skipped":[]}';;
        garbage) reply "$id" '{"state":"ranked"}';;
        extra) reply "$id" "{\"state\":\"ranked\",\"choices\":[{\"id\":$cid,\"factors\":[],\"reason\":\"\"}],\"step\":\"s\",\"skipped\":[],\"extra\":1}";;
        text) reply "$id" '"nonsense"';;
        slow) continue;;
        die) exit 3;;
        error) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"no"}}\n' "$id";;
        *) reply "$id" '{}';;
      esac;;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox(dispatch: &str, mode: &str) -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(format!("{STRATEGY}{dispatch}{mode}"));
    let sb = Sandbox::new(opts);
    for agent in ["claude", "codex"] {
        sb.stub(agent, Recipe::Ok);
    }
    // Signed in: the login indicators the status reads.
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    sb
}

fn dispatch(fallback: &str) -> String {
    format!("dispatch:\n  engine: plugin:{ID}\n  engineFallback: {fallback}\n  timeoutMs: 3000\n")
}

fn install(sb: &Sandbox, point: &str, mode: &str) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}], "contributes": {point: {}}
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("mode"), mode).unwrap();
    dir
}

fn mode(dir: &std::path::Path, mode: &str) {
    fs::write(dir.join("mode"), mode).unwrap();
}

fn calls(dir: &std::path::Path) -> usize {
    fs::read_to_string(dir.join("calls.txt")).map_or(0, |t| t.lines().count())
}

fn enable(sb: &Sandbox, service: &Service) {
    let reply = sb.http(service, "plugin.enable", json!({"id": ID, "grant": true}));
    assert_eq!(reply.status, 200, "{}", reply.body);
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn preview(sb: &Sandbox, service: &Service) -> Value {
    let repo = sb.repo().display().to_string();
    ok(
        sb,
        service,
        "dispatch.preview",
        json!({"repo": repo, "goal": "add a test", "kind": "tests", "delegationEnforcement": "cooperative"}),
    )
}

fn explain(sb: &Sandbox, service: &Service) -> Value {
    let repo = sb.repo().display().to_string();
    ok(
        sb,
        service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "add a test", "kind": "tests", "via": "dispatch", "delegationEnforcement": "cooperative"}),
    )
}

fn codes(explanation: &Value) -> Vec<String> {
    explanation["uncertainty"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u["code"].as_str().map(str::to_owned))
        .collect()
}

fn rewrite(sb: &Sandbox, from: &str, to: &str) {
    let path = sb.pacer_home().join("strategy.yaml");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{text}");
    fs::write(path, text.replace(from, to)).unwrap();
}

/// E1: a plugin that ranks answers the preview: its engine, its proposal, the selected
/// candidate, and the request it was sent (`decision.decide`, protocol shape).
#[test]
fn e1_a_ranking_engine_answers_the_preview() {
    let sb = sandbox(&dispatch("queue"), "");
    let dir = install(&sb, "decision", "rank");
    let service = sb.serve_ready();
    enable(&sb, &service);
    let preview = preview(&sb, &service);
    assert_eq!(
        preview["engine"],
        json!({"id": format!("plugin:{ID}"), "version": "1"})
    );
    assert_eq!(preview["validation"], "valid", "{preview}");
    assert_eq!(preview["recommendedAction"], "select");
    assert_eq!(preview["proposal"]["state"], "ranked");
    assert_eq!(preview["proposal"]["step"], "stub");
    let id = preview["request"]["candidates"][0]["id"].clone();
    assert_eq!(preview["proposal"]["choices"][0]["id"], id, "{preview}");
    assert!(preview["outputHash"].is_string() && preview["inputHash"].is_string());
    assert!(preview.get("fallback").is_none(), "{preview}");
    assert_eq!(
        preview["uncertainty"].as_array().unwrap().last().unwrap(),
        "Preview uses cached observations and makes no reservation; dispatch may differ."
    );
    let sent: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("last.txt")).unwrap()).unwrap();
    assert_eq!(sent["method"], "decision.decide");
    assert_eq!(sent["params"]["schemaVersion"], 1);
    assert_eq!(sent["params"]["config"]["engine"], format!("plugin:{ID}"));
    assert_eq!(sent["params"]["requestId"], preview["request"]["requestId"]);
}

/// E2: every failure of the engine is a failed decision. Under `engineFallback: queue` the
/// preview carries the failure and the `onNoMatch` action; under `ladder` the ladder answers
/// and says what it fell back from. A crash, an error reply, malformed output, an unknown
/// candidate id, an extra key and a call that outlasts the decision's timer each count.
#[test]
fn e2_a_failing_engine_queues_or_falls_back_to_the_ladder() {
    let sb = sandbox(&dispatch("queue"), "");
    let dir = install(&sb, "decision", "garbage");
    let service = sb.serve_ready();
    enable(&sb, &service);
    for (name, validation) in [
        ("garbage", "invalid"),
        ("text", "invalid"),
        ("unknown", "invalid"),
        ("extra", "invalid"),
        ("error", "invalid"),
        ("die", "invalid"),
        ("slow", "timeout"),
    ] {
        mode(&dir, name);
        let queued = preview(&sb, &service);
        assert_eq!(queued["validation"], validation, "{name}: {queued}");
        assert_eq!(queued["engine"]["id"], format!("plugin:{ID}"), "{name}");
        assert_eq!(queued["proposal"], Value::Null, "{name}");
        assert_eq!(queued["outputHash"], Value::Null, "{name}");
        assert_eq!(queued["recommendedAction"], "queue", "{name}");
        assert!(queued.get("fallback").is_none(), "{name}: {queued}");
    }
    rewrite(&sb, "engineFallback: queue", "engineFallback: ladder");
    for (name, validation) in [
        ("garbage", "invalid"),
        ("die", "invalid"),
        ("slow", "timeout"),
    ] {
        mode(&dir, name);
        let fell = preview(&sb, &service);
        assert_eq!(
            fell["engine"],
            json!({"id": "ladder", "version": "1"}),
            "{name}"
        );
        assert_eq!(fell["validation"], "valid", "{name}: {fell}");
        assert_eq!(
            fell["fallback"],
            json!({"from": format!("plugin:{ID}"), "reason": validation}),
            "{name}"
        );
    }
}

/// E3: no-match is a valid answer (the `onNoMatch` action); a second preview of a running engine
/// does not start another process.
#[test]
fn e3_a_no_match_answer_is_valid() {
    let sb = sandbox(&dispatch("ladder"), "");
    let dir = install(&sb, "decision", "nomatch");
    let service = sb.serve_ready();
    enable(&sb, &service);
    let preview = preview(&sb, &service);
    assert_eq!(preview["validation"], "valid", "{preview}");
    assert_eq!(preview["recommendedAction"], "queue");
    assert_eq!(preview["proposal"]["state"], "no-match");
    assert!(preview.get("fallback").is_none());
    assert_eq!(calls(&dir), 1);
}

/// E4: a plugin that is missing, disabled, not granted, or does not contribute `decision` cannot
/// answer: the preview fails the decision (it never reports `unavailable`).
#[test]
fn e4_a_plugin_that_cannot_answer_fails_the_decision() {
    let sb = sandbox(&dispatch("queue"), "");
    let service = sb.serve_ready();
    // Missing.
    let missing = preview(&sb, &service);
    assert_eq!(missing["validation"], "invalid", "{missing}");
    assert_eq!(missing["recommendedAction"], "queue");
    // Present but not granted.
    let dir = install(&sb, "decision", "rank");
    let ungranted = preview(&sb, &service);
    assert_eq!(ungranted["validation"], "invalid", "{ungranted}");
    assert_eq!(calls(&dir), 0);
    // Granted: it ranks.
    enable(&sb, &service);
    assert_eq!(preview(&sb, &service)["validation"], "valid");
    // Disabled again.
    ok(&sb, &service, "plugin.disable", json!({"id": ID}));
    let disabled = preview(&sb, &service);
    assert_eq!(disabled["validation"], "invalid", "{disabled}");
    assert_eq!(calls(&dir), 1);
}

#[test]
fn e5_a_plugin_that_does_not_contribute_decision_is_not_asked() {
    let sb = sandbox(&dispatch("ladder"), "");
    let dir = install(&sb, "observation", "rank");
    let service = sb.serve_ready();
    enable(&sb, &service);
    let fell = preview(&sb, &service);
    assert_eq!(fell["engine"]["id"], "ladder", "{fell}");
    assert_eq!(fell["fallback"]["reason"], "invalid", "{fell}");
    assert_eq!(calls(&dir), 0);
}

/// E6: an explanation starts nothing. A plugin that is not running is `engine_not_running` and the
/// ladder ranks; once a preview has started it, the explanation asks it and reports its engine.
#[test]
fn e6_an_explanation_asks_only_a_running_engine() {
    let sb = sandbox(&dispatch("queue"), "");
    let dir = install(&sb, "decision", "rank");
    let service = sb.serve_ready();
    enable(&sb, &service);
    let idle = explain(&sb, &service);
    assert_eq!(calls(&dir), 0, "an explanation must not start the plugin");
    assert!(
        codes(&idle).contains(&"engine_not_running".to_owned()),
        "{idle}"
    );
    assert_eq!(idle["engine"]["id"], "ladder");
    assert_eq!(
        idle["engine"]["fallback"],
        json!({"from": format!("plugin:{ID}"), "reason": "engine_not_running"})
    );
    assert!(!dir.join("pid.txt").exists());
    // A preview starts it.
    preview(&sb, &service);
    assert_eq!(calls(&dir), 1);
    let running = explain(&sb, &service);
    assert_eq!(calls(&dir), 2, "{running}");
    assert!(
        !codes(&running).contains(&"engine_not_running".to_owned()),
        "{running}"
    );
    assert_eq!(
        running["engine"],
        json!({"id": format!("plugin:{ID}"), "version": "1"}),
        "{running}"
    );
    assert_eq!(running["outcome"], "select", "{running}");
    // A running engine that fails queues the explanation (`engine_failed`), or falls back.
    mode(&dir, "garbage");
    let failed = explain(&sb, &service);
    assert_eq!(failed["outcome"], "queue", "{failed}");
    assert!(
        failed["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "engine_failed"),
        "{failed}"
    );
    rewrite(&sb, "engineFallback: queue", "engineFallback: ladder");
    let fell = explain(&sb, &service);
    assert_eq!(fell["engine"]["id"], "ladder", "{fell}");
    assert_eq!(fell["engine"]["fallback"]["reason"], "invalid", "{fell}");
    assert_eq!(fell["outcome"], "select", "{fell}");
}

/// E7: a closed policy changes nothing for an engine (the decision has no admission of its
/// own; a veto is the policy plugins' job), and a `via: delegate` explanation never asks it.
#[test]
fn e7_a_closed_policy_and_delegate_explanations_do_not_involve_the_engine() {
    let sb = sandbox(
        &dispatch("queue"),
        "plugins:\n  policy:\n    mode: closed\n",
    );
    let dir = install(&sb, "decision", "rank");
    let service = sb.serve_ready();
    enable(&sb, &service);
    assert_eq!(preview(&sb, &service)["validation"], "valid");
    let repo = sb.repo().display().to_string();
    let before = calls(&dir);
    let ranked = ok(
        &sb,
        &service,
        "dispatch.explain",
        json!({"repo": repo, "goal": "g", "kind": "tests", "via": "delegate"}),
    );
    assert_eq!(calls(&dir), before);
    assert!(
        !codes(&ranked).contains(&"engine_not_running".to_owned()),
        "{ranked}"
    );
}
