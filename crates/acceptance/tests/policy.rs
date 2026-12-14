//! S2.13 scenarios: policy plugins in `pacer serve`, with the TypeScript core off, through the
//! real `pacer _attempt-exec` gate. Delegation is answered natively over HTTP, so the admission
//! gate consults the plugin the service runs. Fixture plugins are `/bin/sh` programs in the
//! sandbox's own `PACER_HOME`; nothing here touches an installed plugin or the real home.
//! The sandbox sets `PACER_LOGIN_ENV=off` for every pacer process, and no agent is ever run
//! (tasks only queue).
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";
const ID: &str = "fx-policy";

/// `policy.before` records what it was sent, can ask for the requests in `reqs.txt`, edits
/// the strategy when `flip` exists, and answers with `verdict.txt`. `$/event` lines are kept.
const DRIVER: &str = r#"#!/bin/sh
mode=$(cat mode 2>/dev/null)
[ "$mode" = dead ] && exit 5
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
echo $$ > pid.txt
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  case "$line" in *'"method":"$/event"'*) printf '%s\n' "$line" >> events.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      printf '%s\n' "$line" > hello.txt
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"policy\"],\"features\":[\"policyObservations\",\"policyRedactionMetadata\"]}";;
    *'"method":"policy.before"'*)
      printf '%s\n' "$line" > last.txt
      [ "$mode" = hang ] && continue
      if [ -f flip ]; then
        sed 's/mode: closed/mode: open/' "$PACER_HOME/strategy.yaml" > "$PACER_HOME/strategy.new" \
          && cat "$PACER_HOME/strategy.new" > "$PACER_HOME/strategy.yaml"
      fi
      : > ans.txt
      if [ -f reqs.txt ]; then
        while IFS= read -r req <&3; do
          printf '%s\n' "$req"
          IFS= read -r ans
          printf '%s\n' "$ans" >> ans.txt
        done 3< reqs.txt
      fi
      reply "$id" "$(cat verdict.txt 2>/dev/null || echo '{"verdict":"allow"}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox(mode: &str, extra: &str) -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(format!(
        "{STRATEGY}plugins:\n  policy:\n    mode: {mode}\n{extra}"
    ));
    Sandbox::new(opts)
}

fn serve(sb: &mut Sandbox) -> Service {
    sb.serve_ready()
}

fn install(sb: &Sandbox, caps: &[&str]) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut capabilities = vec![json!({"name": "log"})];
    capabilities.extend(caps.iter().map(|c| json!({"name": c})));
    let manifest = json!({
        "id": ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": capabilities, "contributes": {"policy": {}}
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn enable(sb: &Sandbox, service: &Service) {
    let reply = sb.http(service, "plugin.enable", json!({"id": ID, "grant": true}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let strategy = fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    assert!(
        strategy.contains("policy: true"),
        "enable must grant a policy plugin: {strategy}"
    );
}

fn delegate(sb: &Sandbox, service: &Service, goal: &str) -> (u16, Value) {
    let reply = sb.http(
        service,
        "task.delegate",
        json!({"goal": goal, "repo": sb.repo().display().to_string(), "difficulty": "simple"}),
    );
    (reply.status, reply.json())
}

fn refused(reply: &(u16, Value)) -> (String, String) {
    assert_ne!(reply.0, 200, "{}", reply.1);
    let error = &reply.1["error"];
    (
        error["code"]
            .as_str()
            .or_else(|| error["data"]["code"].as_str())
            .unwrap_or_else(|| panic!("{}", reply.1))
            .to_owned(),
        error["message"].as_str().unwrap_or_default().to_owned(),
    )
}

fn created(sb: &Sandbox, service: &Service) -> usize {
    let reply = sb.http(service, "task.list", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["tasks"].as_array().unwrap().len()
}

fn activity(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap_or_default()
}

fn verdict(dir: &std::path::Path, value: &Value) {
    fs::write(dir.join("verdict.txt"), value.to_string()).unwrap();
}

/// 1, 3, 4 and the closed-mode matrix: nothing allows by default.
#[test]
fn p1_closed_mode_fails_closed_on_every_kind_of_failure() {
    let mut sb = sandbox("closed", "");
    let dir = install(&sb, &[]);
    fs::write(dir.join("mode"), "dead").unwrap();
    let service = serve(&mut sb);
    enable(&sb, &service);
    // A policy plugin that cannot start: `unavailable`, and no task is created.
    let reply = delegate(&sb, &service, "first goal");
    let (code, message) = refused(&reply);
    assert_eq!(code, "unavailable", "{reply:?}");
    assert!(message.contains(ID), "{message}");
    assert_eq!(created(&sb, &service), 0);
    // It starts now (the crash window is cleared by enable); a veto names reason and plugin.
    fs::remove_file(dir.join("mode")).unwrap();
    enable(&sb, &service);
    verdict(
        &dir,
        &json!({"verdict": "veto", "reason": "no changelogs today"}),
    );
    let reply = delegate(&sb, &service, "second goal");
    let (code, message) = refused(&reply);
    assert_eq!(code, "not_allowed", "{reply:?}");
    assert_eq!(message, "no changelogs today");
    assert!(
        reply.1.to_string().contains(&format!("plugin {ID}")),
        "{reply:?}"
    );
    assert!(activity(&sb).contains("no changelogs today"));
    // An amendment that picks the executor, a malformed verdict, a verdict with extra keys.
    for bad in [
        json!({"verdict": "amend", "amend": {"requestedExecutor": "codex"}}),
        json!({"verdict": "amend", "amend": {"placement": "current"}}),
        json!("allow"),
        json!({"verdict": "allow", "note": "x"}),
    ] {
        verdict(&dir, &bad);
        let reply = delegate(&sb, &service, "third goal");
        let (code, message) = refused(&reply);
        assert_eq!(
            (code.as_str(), message.as_str()),
            ("not_allowed", "Policy decision failed"),
            "{bad}: {reply:?}"
        );
    }
    assert_eq!(created(&sb, &service), 0);
    // A policy plugin that does not answer in time.
    fs::write(dir.join("mode"), "hang").unwrap();
    sb.http(&service, "plugin.disable", json!({"id": ID}));
    enable(&sb, &service);
    let started = std::time::Instant::now();
    let reply = delegate(&sb, &service, "slow goal");
    let (code, message) = refused(&reply);
    assert_eq!(
        (code.as_str(), message.as_str()),
        ("not_allowed", "Policy decision failed"),
        "{reply:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
    // Only an allow creates a task.
    fs::remove_file(dir.join("mode")).unwrap();
    sb.http(&service, "plugin.disable", json!({"id": ID}));
    enable(&sb, &service);
    verdict(&dir, &json!({"verdict": "allow"}));
    let reply = delegate(&sb, &service, "fourth goal");
    assert_eq!(reply.0, 200, "{reply:?}");
    assert_eq!(reply.1["result"]["state"], "queued");
    assert_eq!(created(&sb, &service), 1);
    // A grant edited to say `policy: false` does not opt a policy plugin out.
    let path = sb.pacer_home().join("strategy.yaml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("policy: true", "policy: false");
    fs::write(&path, text).unwrap();
    verdict(&dir, &json!({"verdict": "veto", "reason": "still asked"}));
    let reply = delegate(&sb, &service, "flag goal");
    assert_eq!(
        refused(&reply),
        ("not_allowed".to_owned(), "still asked".to_owned()),
        "{reply:?}"
    );
    // The folder is removed while a policy grant stays: it cannot be verified, so it denies.
    // (A grant that does not say `policy` is skipped when its folder is gone: a library test.)
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("policy: false", "policy: true"),
    )
    .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let reply = delegate(&sb, &service, "fifth goal");
    let (code, message) = refused(&reply);
    assert_eq!(code, "not_allowed", "{reply:?}");
    assert!(message.contains("cannot be verified"), "{message}");
    assert_eq!(created(&sb, &service), 1);
}

/// 2: open mode continues, and one warning names the plugin.
#[test]
fn p2_open_mode_continues_and_warns_naming_the_plugin() {
    let mut sb = sandbox("open", "");
    let dir = install(&sb, &[]);
    fs::write(dir.join("mode"), "dead").unwrap();
    let service = serve(&mut sb);
    enable(&sb, &service);
    let reply = delegate(&sb, &service, "first goal");
    assert_eq!(reply.0, 200, "{reply:?}");
    let result = &reply.1["result"];
    assert_eq!(result["state"], "queued");
    let warnings = result["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].as_str().unwrap().contains(ID), "{warnings:?}");
    assert_eq!(
        activity(&sb).matches("plugin fx-policy: delegate").count(),
        1
    );
    // A veto still blocks in open mode; a bad amendment is ignored with the same warning.
    fs::remove_file(dir.join("mode")).unwrap();
    enable(&sb, &service);
    verdict(&dir, &json!({"verdict": "veto", "reason": "not now"}));
    let reply = delegate(&sb, &service, "second goal");
    assert_eq!(refused(&reply).0, "not_allowed", "{reply:?}");
    verdict(
        &dir,
        &json!({"verdict": "amend", "amend": {"requestedExecutor": "codex"}}),
    );
    let reply = delegate(&sb, &service, "third goal");
    assert_eq!(reply.0, 200, "{reply:?}");
    assert!(
        reply.1["result"]["warnings"]
            .to_string()
            .contains("ignored in open mode")
    );
    assert_eq!(created(&sb, &service), 2);
}

/// 5, 7 and the hello features: what the plugin sees, the key, tasks.read and events.
#[test]
fn p3_a_plugin_sees_only_what_it_may_and_reads_tasks_and_events_when_granted() {
    let mut sb = sandbox("closed", "");
    let dir = install(&sb, &[]);
    let service = serve(&mut sb);
    enable(&sb, &service);
    let reply = delegate(&sb, &service, "secret goal text");
    assert_eq!(reply.0, 200, "{reply:?}");
    let hello: Value =
        serde_json::from_str(fs::read_to_string(dir.join("hello.txt")).unwrap().trim()).unwrap();
    let features = hello["params"]["features"].to_string();
    assert!(
        features.contains("policyObservations") && features.contains("policyRedactionMetadata"),
        "{features}"
    );
    let sent = fs::read_to_string(dir.join("last.txt")).unwrap();
    assert!(!sent.contains("secret goal text"), "{sent}");
    let sent: Value = serde_json::from_str(sent.trim()).unwrap();
    let input = &sent["params"]["input"];
    assert_eq!(input["goal"], "");
    assert!(
        input["repo"].as_str().unwrap().starts_with("repo:"),
        "{sent}"
    );
    assert_eq!(input["goalLength"], 16);
    let key = sb.pacer_home().join("state/policy-hmac.key");
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // A key that is not private is refused (7), in either mode. (The directory case is a
    // library test: opening the store repairs a loose `state` mode before the hook runs.)
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    let reply = delegate(&sb, &service, "another goal");
    let (code, message) = refused(&reply);
    assert_eq!(code, "not_allowed", "{reply:?}");
    assert!(
        message.starts_with("Policy hash key cannot be accessed safely ("),
        "{message}"
    );
    assert!(
        message.contains("policy-hmac.key") && message.contains("0600"),
        "{message}"
    );
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(delegate(&sb, &service, "after the repair").0, 200);
    drop(service);

    // With tasks.read and events.subscribe the plugin sees the goal, reads the tasks, and
    // is told about new ones.
    let mut sb = sandbox("closed", "");
    let dir = install(&sb, &["tasks.read", "events.subscribe"]);
    fs::write(
        dir.join("reqs.txt"),
        [
            json!({"jsonrpc": "2.0", "id": 901, "method": "capability.tasks.list", "params": {"limit": 10}}),
            json!({"jsonrpc": "2.0", "id": 902, "method": "capability.events.subscribe", "params": {"types": ["task", "activity"]}}),
            json!({"jsonrpc": "2.0", "id": 903, "method": "capability.fs.read", "params": {"path": "/etc/hosts"}}),
        ]
        .iter()
        .map(|r| format!("{r}\n"))
        .collect::<String>(),
    )
    .unwrap();
    let service = serve(&mut sb);
    enable(&sb, &service);
    let first = delegate(&sb, &service, "visible goal text");
    assert_eq!(first.0, 200, "{first:?}");
    let sent = fs::read_to_string(dir.join("last.txt")).unwrap();
    assert!(sent.contains("visible goal text"), "{sent}");
    let answers: Vec<Value> = fs::read_to_string(dir.join("ans.txt"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        answers[0]["result"]["tasks"].as_array().map(Vec::len),
        Some(0),
        "{answers:?}"
    );
    assert_eq!(answers[1]["result"]["ok"], true, "{answers:?}");
    assert_eq!(
        answers[2]["error"]["data"]["code"], "capability_denied",
        "{answers:?}"
    );
    // A veto is written to the activity feed: an event after the subscription, delivered to
    // the plugin that subscribed (and not the earlier ones).
    verdict(
        &dir,
        &json!({"verdict": "veto", "reason": "a reason to be heard"}),
    );
    let second = delegate(&sb, &service, "second visible goal");
    assert_eq!(refused(&second).0, "not_allowed", "{second:?}");
    assert!(
        sb.wait_until(Duration::from_secs(20), || fs::read_to_string(
            dir.join("events.txt")
        )
        .is_ok_and(|t| t.contains("a reason to be heard"))),
        "no event arrived: {:?}",
        fs::read_to_string(dir.join("events.txt"))
    );
    let events = fs::read_to_string(dir.join("events.txt")).unwrap();
    assert!(
        events.lines().all(|l| l.contains("\"method\":\"$/event\"")),
        "{events}"
    );
    assert!(events.contains("\"type\":\"activity\""), "{events}");
}

/// 6: the context changes between the decision and the commit.
#[test]
fn p4_a_context_that_changed_during_the_decision_is_a_conflict() {
    let mut sb = sandbox("closed", "");
    let dir = install(&sb, &[]);
    fs::write(dir.join("flip"), "").unwrap();
    let service = serve(&mut sb);
    enable(&sb, &service);
    let reply = delegate(&sb, &service, "a goal");
    assert_eq!(refused(&reply).0, "conflict", "{reply:?}");
    assert_eq!(created(&sb, &service), 0);
}

/// Integration: the drain consults the same live provider as delegation even in open mode.
#[cfg(feature = "test-seams")]
#[test]
fn p5_open_mode_route_veto_prevents_launch_after_delegate_allow() {
    use pacer_acceptance::Recipe;
    let mut sb = sandbox("open", "");
    let strategy_path = sb.pacer_home().join("strategy.yaml");
    let strategy = fs::read_to_string(&strategy_path)
        .unwrap()
        .replace(
            "{kind: claude}",
            "{kind: claude, usage: unmetered, usage_source: unmetered}",
        )
        .replace(
            "{kind: codex}",
            "{kind: codex, usage: unmetered, usage_source: unmetered}",
        );
    fs::write(strategy_path, strategy).unwrap();
    sb.stub("claude", Recipe::Ok);
    sb.stub("codex", Recipe::Ok);
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    fs::write(
        sb.pacer_home().join(".test-machine.json"),
        r#"{"pressure":1,"load_per_core":0}"#,
    )
    .unwrap();
    let dir = install(&sb, &[]);
    let driver = DRIVER.replace(
        "      [ \"$mode\" = hang ] && continue",
        r#"      case "$line" in *'"decision":"route"'*)
        printf '%s\n' "$line" > route.txt
        reply "$id" '{"verdict":"veto","reason":"integration route veto"}'
        continue;; esac
      [ "$mode" = hang ] && continue"#,
    );
    assert_ne!(driver, DRIVER);
    fs::write(dir.join("run.sh"), driver).unwrap();
    let service = serve(&mut sb);
    enable(&sb, &service);
    let reply = delegate(&sb, &service, "route policy integration");
    assert_eq!(reply.0, 200, "{}", reply.1);
    let id = reply.1["result"]["task_id"].as_str().unwrap();
    assert!(
        sb.wait_until(Duration::from_secs(30), || {
            let task = sb.http(&service, "task.get", json!({"id":id})).json();
            task["result"]
                .to_string()
                .contains("integration route veto")
        }),
        "route veto was not recorded: {}",
        sb.http(&service, "task.get", json!({"id":id})).body
    );
    assert!(
        dir.join("route.txt").exists(),
        "the provider never saw route"
    );
    assert!(
        !sb.pacer_home().join(".test-launches.jsonl").exists(),
        "a vetoed task launched"
    );
    let task = sb.http(&service, "task.get", json!({"id":id})).json();
    assert_eq!(task["result"]["state"], "queued", "{task}");
}
