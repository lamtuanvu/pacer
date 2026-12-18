#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A6 scenarios, with the core off: a message turn is admitted by the same policy plugins
//! as `task.delegate` before anything starts. An allowing plugin lets the turn run; a veto, a
//! timeout, a crash and a closed policy no plugin can answer hold it (the messages stay
//! pending, the sender is told why, and the claude stub is never started again); an open
//! policy goes on without a plugin that cannot answer. Fixture plugins are `/bin/sh` programs
//! in the sandbox's own `PACER_HOME`; stub agents are first on `PATH`; `HOME` and `PACER_HOME`
//! are temporary; the login shell is never read (`PACER_LOGIN_ENV=off`).
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const ID: &str = "fx-policy";
const WAIT: Duration = Duration::from_secs(90);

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
      printf '%s\n' "$line" >> all.txt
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
      case "$line" in
        *'"decision":"route"'*) f=route-verdict.txt;;
        *) f=verdict.txt;;
      esac
      reply "$id" "$(cat $f 2>/dev/null || cat verdict.txt 2>/dev/null || echo '{"verdict":"allow"}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn setup(mode: &str) -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(format!("{STRATEGY}plugins:\n  policy:\n    mode: {mode}\n"));
    let sb = Sandbox::new(opts);
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    sb
}

/// The claude stub; every protocol start appends a line to the returned file.
fn claude(sb: &Sandbox) -> PathBuf {
    let scenario = Scenario {
        turns: vec![
            vec![Act::text("first"), Act::ok("first result")],
            vec![Act::text("second"), Act::ok("second result")],
        ],
        ..Scenario::default()
    };
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("claude-starts").join("starts.log");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) echo \"start $*\" >> '{}'; PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            starts.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    starts
}

fn starts(log: &Path) -> usize {
    fs::read_to_string(log).map_or(0, |t| t.lines().count())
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

fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn message(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| pacer_store::messages::get(&mut store, id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn settled_after(sb: &Sandbox, id: &str, n: usize) -> Value {
    let done = |t: &Value| {
        t["state"] == "done"
            && t["run"].is_null()
            && t["attempts"].as_array().map_or(0, Vec::len) >= n
            && t["pendingTurn"].is_null()
    };
    assert!(
        sb.wait_until(WAIT, || done(&stored(sb, id))),
        "never settled: {}",
        stored(sb, id)
    );
    stored(sb, id)
}

fn delegate(sb: &Sandbox, service: &Service) -> String {
    let reply = sb.http(
        service,
        "task.delegate",
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn send(sb: &Sandbox, service: &Service, id: &str, body: &str) -> Value {
    let reply = sb.http(
        service,
        "msg.send",
        json!({"to": format!("task:{id}"), "body": body}),
    );
    let reply = reply.json();
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
}

/// A settled first attempt in a service whose policy plugin is installed but not yet granted.
fn settled(mode: &str, plugin_mode: &str) -> (Sandbox, Service, String, PathBuf, PathBuf) {
    let sb = setup(mode);
    let log = claude(&sb);
    let dir = install(&sb, &[]);
    fs::write(dir.join("mode"), plugin_mode).unwrap();
    let service = sb.serve_ready();
    let id = delegate(&sb, &service);
    assert_eq!(settled_after(&sb, &id, 1)["state"], "done");
    assert_eq!(starts(&log), 1);
    (sb, service, id, log, dir)
}

/// A held turn: the message waits, the task is as it was, and nothing was started.
fn held(sb: &Sandbox, id: &str, log: &Path, reply: &Value, why: &str) {
    assert_eq!(reply["delivery"], "held", "{reply}");
    assert!(
        reply["hold"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains(why),
        "{reply}"
    );
    let m = message(sb, reply["message"]["id"].as_str().unwrap());
    assert_eq!(m["status"], "pending", "{m}");
    let t = stored(sb, id);
    assert_eq!(t["state"], "done", "{t}");
    assert!(t["pendingTurn"].is_null(), "{t}");
    assert_eq!(t["attempts"].as_array().unwrap().len(), 1, "{t}");
    assert_eq!(starts(log), 1, "an agent was started for a held turn");
    assert!(!sb.pacer_home().join("runs").join(id).join("2").exists());
}

#[test]
fn t1_an_allowing_plugin_is_asked_and_the_turn_runs() {
    let (sb, service, id, log, dir) = settled("closed", "");
    enable(&sb, &service);
    let reply = send(&sb, &service, &id, "please add a summary line");
    assert!(
        matches!(reply["delivery"].as_str(), Some("turn_started" | "queued")),
        "{reply}"
    );
    settled_after(&sb, &id, 2);
    assert_eq!(starts(&log), 2);
    let asked = fs::read_to_string(dir.join("all.txt")).unwrap();
    let first = asked.lines().next().unwrap();
    assert!(first.contains("\"decision\":\"delegate\""), "{asked}");
    assert!(
        first.contains("\"requestedExecutor\":\"claude-code\""),
        "{asked}"
    );
    assert_eq!(
        message(&sb, reply["message"]["id"].as_str().unwrap())["status"],
        "delivered"
    );
}

#[test]
fn t2_a_veto_holds_the_turn_tells_the_sender_and_a_later_allow_delivers_both() {
    let (sb, service, id, log, dir) = settled("closed", "");
    enable(&sb, &service);
    fs::write(
        dir.join("verdict.txt"),
        r#"{"verdict":"veto","reason":"not today"}"#,
    )
    .unwrap();
    let reply = send(&sb, &service, &id, "first try");
    held(&sb, &id, &log, &reply, "not today");
    assert_eq!(reply["hold"]["plugin"], ID);
    // The sender (the person) is told why, in the thread, and the activity log says so.
    let log_msgs = sb.http(&service, "msg.log", json!({"task": id})).json();
    assert!(log_msgs.to_string().contains("[held]"), "{log_msgs}");
    let activity =
        fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap_or_default();
    assert!(
        activity.contains(&format!("Messages to task {id} are held: not today")),
        "{activity}"
    );
    // Policy admits the next one: one turn carries both messages.
    fs::write(dir.join("verdict.txt"), r#"{"verdict":"allow"}"#).unwrap();
    let again = send(&sb, &service, &id, "second try");
    assert!(
        matches!(again["delivery"].as_str(), Some("turn_started" | "queued")),
        "{again}"
    );
    settled_after(&sb, &id, 2);
    assert_eq!(starts(&log), 2);
    for m in [&reply, &again] {
        assert_eq!(
            message(&sb, m["message"]["id"].as_str().unwrap())["status"],
            "delivered"
        );
    }
}

#[test]
fn t3_a_plugin_that_times_out_holds_a_closed_policy_and_not_an_open_one() {
    let (sb, service, id, log, _dir) = settled("closed", "hang");
    enable(&sb, &service);
    let reply = send(&sb, &service, &id, "anyone there");
    held(&sb, &id, &log, &reply, "Policy decision failed");
    drop(service);
    let (sb, service, id, log, _dir) = settled("open", "hang");
    enable(&sb, &service);
    let reply = send(&sb, &service, &id, "anyone there");
    assert!(
        matches!(reply["delivery"].as_str(), Some("turn_started" | "queued")),
        "{reply}"
    );
    settled_after(&sb, &id, 2);
    assert_eq!(starts(&log), 2);
    drop(sb);
}

#[test]
fn t4_a_plugin_that_crashes_holds_a_closed_policy_and_not_an_open_one() {
    let (sb, service, id, log, _dir) = settled("closed", "dead");
    enable(&sb, &service);
    let reply = send(&sb, &service, &id, "anyone there");
    assert_eq!(reply["delivery"], "held", "{reply}");
    held(&sb, &id, &log, &reply, "");
    drop(service);
    let (sb, service, id, log, _dir) = settled("open", "dead");
    enable(&sb, &service);
    let reply = send(&sb, &service, &id, "anyone there");
    assert!(
        matches!(reply["delivery"].as_str(), Some("turn_started" | "queued")),
        "{reply}"
    );
    settled_after(&sb, &id, 2);
    assert_eq!(starts(&log), 2);
    drop(sb);
}

#[test]
fn t5_a_closed_policy_with_no_plugin_able_to_answer_holds_and_an_open_one_goes_on() {
    for (mode, held_turn) in [("closed", true), ("open", false)] {
        let (sb, service, id, log, _dir) = settled(mode, "");
        // A grant for a plugin that is not installed: nothing can answer for it.
        let path = sb.pacer_home().join("strategy.yaml");
        let strategy = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            format!("{strategy}  installed:\n    ghost-policy: {{version: 1.0.0, capabilities: [log], policy: true}}\n"),
        )
        .unwrap();
        let reply = send(&sb, &service, &id, "anyone there");
        if held_turn {
            held(&sb, &id, &log, &reply, "ghost-policy");
        } else {
            assert!(
                matches!(reply["delivery"].as_str(), Some("turn_started" | "queued")),
                "{reply}"
            );
            settled_after(&sb, &id, 2);
        }
    }
}

fn cli_send(sb: &Sandbox, port: u16, id: &str, body: &str) -> pacer_acceptance::Output {
    let port = port.to_string();
    sb.cli_with_env(
        &[
            ("PACER_PLANNER_SESSION", "ta-planner"),
            ("PACER_PORT", &port),
        ],
        &["msg", "send", "--to", &format!("task:{id}"), body, "--json"],
    )
}

fn thread(sb: &Sandbox, id: &str) -> usize {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| pacer_store::messages::thread(&mut store, id, None, Some(100)).ok())
        .map_or(0, |m| m.len())
}

#[test]
fn t6_the_cli_sends_through_the_service_so_its_policy_plugin_is_asked() {
    let (mut sb, service, id, log, dir) = settled("closed", "");
    enable(&sb, &service);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let to = format!("task:{id}");
    // A person at a terminal goes through a local-human session of the service.
    fs::write(
        dir.join("verdict.txt"),
        r#"{"verdict":"veto","reason":"cli not today"}"#,
    )
    .unwrap();
    let out = sb.cli_tty(&["msg", "send", "--to", &to, "from the cli", "--json"], "");
    assert_eq!(out.code, 0, "{out:?}");
    let reply: Value = serde_json::from_str(&out.stdout).unwrap();
    held(
        &sb,
        &id,
        &log,
        reply.get("result").unwrap_or(&reply),
        "cli not today",
    );
    // Allowed, the same door starts the turn.
    fs::write(dir.join("verdict.txt"), r#"{"verdict":"allow"}"#).unwrap();
    let out = sb.cli_tty(&["msg", "send", "--to", &to, "and again", "--json"], "");
    assert_eq!(out.code, 0, "{out:?}");
    settled_after(&sb, &id, 2);
    assert_eq!(starts(&log), 2);
}

/// A planner session is sent to the service as itself, not answered in process.
#[test]
fn t6b_a_planner_session_message_is_decided_by_the_service() {
    let (sb, service, id, _log, _dir) = settled("closed", "");
    enable(&sb, &service);
    let out = cli_send(&sb, service.port, &id, "as a planner");
    assert_ne!(out.code, 0, "{out:?}");
    assert!(out.stderr.contains("msg_forbidden"), "{out:?}");
}

#[test]
fn t7_with_no_service_the_cli_refuses_a_message_a_policy_plugin_could_veto() {
    let (sb, service, id, log, _dir) = settled("closed", "");
    enable(&sb, &service);
    let before = thread(&sb, &id);
    let port = service.port;
    drop(service);
    let out = cli_send(&sb, port, &id, "nobody answers");
    assert_ne!(out.code, 0, "{out:?}");
    assert_eq!(thread(&sb, &id), before, "a refused message was stored");
    assert_eq!(starts(&log), 1);
    let t = stored(&sb, &id);
    assert!(t["pendingTurn"].is_null() && t["state"] == "done", "{t}");
}

/// A queued turn asks `route` at admission, so a route veto holds the messages and the settled
/// task stays done (it is not failed by the drain).
#[test]
fn t8_a_route_veto_holds_the_messages_and_leaves_the_task_done() {
    let (sb, service, id, log, dir) = settled("closed", "");
    enable(&sb, &service);
    fs::write(
        dir.join("route-verdict.txt"),
        r#"{"verdict":"veto","reason":"route closed"}"#,
    )
    .unwrap();
    let reply = send(&sb, &service, &id, "route me");
    held(&sb, &id, &log, &reply, "route closed");
    let asked = fs::read_to_string(dir.join("all.txt")).unwrap();
    assert!(asked.contains("\"decision\":\"route\""), "{asked}");
}
