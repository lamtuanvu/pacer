#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! M3 A3b scenarios: a managed (work-node) task is routed by the decision engine the strategy
//! names, with the TypeScript core off (`resolveTaskDispatch` and `reserveDispatch` ported into
//! the native drain). The queue drain reserves the task and the `test-seams` launcher records
//! the launch. The engine is the A3 fixture: a `/bin/sh` plugin in the sandbox's own
//! `PACER_HOME` whose `mode` file says what it answers. Stub agents only; nothing here touches
//! an installed plugin or the real home.
//!
//! These roots are cooperative: the scenarios are about the engine's choice, and a strict root
//! judges its runners by native-control enforcement (A3c), which the Codex and Grok stubs here
//! cannot pass. Strict work with an engine is in `strict_enforcement.rs`.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use pacer_lifecycle::AdmissionState;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  grok: {kind: grok, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\n  grok: {}\nrouting:\n  - default: [codex, grok]\n";
const ID: &str = "fx-engine";
const WAIT: Duration = Duration::from_secs(60);
const NOTE: &str =
    "Preview uses cached observations and makes no reservation; dispatch may differ.";

/// `decision.decide` records the request line and answers by `mode` (the A3 fixture, with the
/// modes `first`, `last` and `flip`). A candidate's id is a JSON array in a string; the first
/// and last ones are lifted from the line as it is written.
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
      calls=$(wc -l < calls.txt | tr -d ' ')
      first=$(printf '%s' "$line" | grep -o '"id":"\[[^]]*\]"' | head -1 | cut -d: -f2-)
      last=$(printf '%s' "$line" | grep -o '"id":"\[[^]]*\]"' | tail -1 | cut -d: -f2-)
      [ "$mode" = flip ] && { if [ "$calls" -le 1 ]; then mode=last; else mode=first; fi; }
      choose() { reply "$id" "{\"state\":\"ranked\",\"choices\":[{\"id\":$1,\"factors\":[1],\"reason\":\"stub\"}],\"step\":\"stub\",\"skipped\":[]}"; }
      case "$mode" in
        first) choose "$first";;
        last) choose "$last";;
        unknown) reply "$id" '{"state":"ranked","choices":[{"id":"nope","factors":[],"reason":"x"}],"step":"stub","skipped":[]}';;
        nomatch) reply "$id" '{"state":"no-match","reason":"nothing fits","skipped":[]}';;
        garbage) reply "$id" '{"state":"ranked"}';;
        slow) continue;;
        die) exit 3;;
        error) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"no"}}\n' "$id";;
        *) reply "$id" '{}';;
      esac;;
    *) reply "$id" '{}';;
  esac
done
"#;

fn sandbox(dispatch: &str, mode: &str) -> (Sandbox, PathBuf) {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}{dispatch}"),
    )
    .unwrap();
    let log = sb.scratch("service-manager-calls").join("calls.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
    }
    for agent in ["claude", "codex"] {
        sb.stub(agent, Recipe::Ok);
    }
    sb.stub_script(
        "grok",
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'grok 1.0.0' ;;\n  --help) printf 'Commands:\\n  whoami   Show the account\\n' ;;\n  whoami) echo '{\"isAuthenticated\":true,\"status\":\"authenticated\"}' ;;\nesac\nexit 0\n",
    );
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    let dir = install(&sb, mode);
    (sb, dir)
}

fn dispatch(fallback: &str, extra: &str) -> String {
    format!(
        "dispatch:\n  engine: plugin:{ID}\n  engineFallback: {fallback}\n  timeoutMs: 3000\n{extra}"
    )
}

fn install(sb: &Sandbox, mode: &str) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}], "contributes": {"decision": {}}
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

fn calls(dir: &std::path::Path) -> usize {
    fs::read_to_string(dir.join("calls.txt")).map_or(0, |t| t.lines().count())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// A service with the engine plugin granted.
fn serve(sb: &Sandbox) -> Service {
    let service = sb.serve_ready();
    ok(
        sb,
        &service,
        "plugin.enable",
        json!({"id": ID, "grant": true}),
    );
    service
}

/// A cooperative managed root (a strict submit, its node rewritten while paused), submitted while the drain is paused so the engine plugin is granted
/// before the first resolve.
fn managed(sb: &Sandbox, service: &Service) -> String {
    ok(sb, service, "delegation.pause", json!({"for": "1h"}));
    let submitted = ok(
        sb,
        service,
        "dispatch.submit",
        json!({"goal": "write the changelog entry", "repo": sb.repo().display().to_string(),
            "options": {"delegationEnforcement": "strict", "difficulty": "simple"}}),
    );
    let id = submitted["task_id"].as_str().unwrap().to_owned();
    // New managed work is always strict, but older work nodes are cooperative and run on the
    // same drain: rewrite the node so the scenario judges the engine's choice alone.
    AdmissionState::open(sb.pacer_home())
        .unwrap()
        .tasks
        .connection()
        .unwrap()
        .execute(
            "UPDATE work_nodes SET options=json_set(options,'$.delegationEnforcement','cooperative') WHERE task_id=?",
            [&id],
        )
        .unwrap();
    ok(sb, service, "delegation.resume", json!({}));
    id
}

fn launches(sb: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sb.pacer_home().join(".test-launches.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn launched(sb: &Sandbox, id: &str) -> usize {
    launches(sb).iter().filter(|l| l["id"] == id).count()
}

fn task(sb: &Sandbox, service: &Service, id: &str) -> Value {
    ok(sb, service, "task.get", json!({"id": id}))
}

/// The text column of `sql`, one row each, as JSON.
fn rows(sb: &Sandbox, sql: &str, id: &str) -> Vec<Value> {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
    let db = state.tasks.connection().unwrap();
    let mut statement = db.prepare(sql).unwrap();
    statement
        .query_map([id], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|data| serde_json::from_str(&data.unwrap()).unwrap())
        .collect()
}

fn decisions(sb: &Sandbox, id: &str) -> Vec<Value> {
    rows(
        sb,
        "SELECT data FROM work_decisions WHERE task_id=? ORDER BY attempt",
        id,
    )
}

fn reserved(sb: &Sandbox, id: &str) -> Vec<Value> {
    rows(
        sb,
        "SELECT data FROM work_events WHERE task_id=? AND kind='dispatch.reserved' ORDER BY seq",
        id,
    )
}

fn reservations(sb: &Sandbox, id: &str) -> Vec<Value> {
    rows(
        sb,
        "SELECT json_object('runner',runner,'pools',json(pools),'estimate',estimate,'root',root_id) FROM work_reservations WHERE task_id=?",
        id,
    )
}

/// The request the engine was last sent.
fn sent(dir: &std::path::Path) -> Value {
    serde_json::from_str(&fs::read_to_string(dir.join("last.txt")).unwrap()).unwrap()
}

fn candidate_ids(request: &Value) -> Vec<Value> {
    request["params"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].clone())
        .collect()
}

fn no_service_manager_call(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(
        !log.exists(),
        "a service manager was reached: {}",
        fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// G1: the plugin, not the ladder, picks the runner of a managed task. The ladder would take
/// the first candidate (codex); the plugin names the last one. The choice is reserved
/// (`work_reservations`), recorded with the decision (`work_decisions`), announced
/// (`dispatch.reserved`, once at admission and once after the launch-time resolve), and the
/// dashboard's tree reads it back.
#[test]
fn g1_the_plugin_picks_the_runner_and_the_rows_are_written() {
    let (sb, dir) = sandbox(&dispatch("queue", ""), "last");
    let service = serve(&sb);
    let id = managed(&sb, &service);
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id) == 1),
        "never launched"
    );
    let request = sent(&dir);
    let candidates = candidate_ids(&request);
    assert_eq!(candidates.len(), 2, "{request}");
    let t = task(&sb, &service, &id);
    assert_eq!(t["state"], "running", "{t}");
    assert_eq!(
        t["executor"], "grok",
        "the plugin's choice, not the ladder's: {t}"
    );
    assert_eq!(launches(&sb)[0]["executor"], "grok");
    assert_eq!(calls(&dir), 2, "one resolve and one launch-time resolve");

    let rows = decisions(&sb, &id);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let decision = &rows[0];
    assert_eq!(
        decision["engine"],
        json!({"id": format!("plugin:{ID}"), "version": "1"})
    );
    assert_eq!(decision["validation"], "valid");
    assert_eq!(decision["recommendedAction"], "select");
    assert_eq!(decision["proposal"]["state"], "ranked");
    assert_eq!(decision["selectedCandidateId"], candidates[1], "{decision}");
    assert_eq!(decision["proposal"]["choices"][0]["id"], candidates[1]);
    assert!(decision["inputHash"].is_string() && decision["outputHash"].is_string());
    assert!(decision.get("fallback").is_none());
    let uncertainty = decision["uncertainty"].as_array().unwrap();
    assert!(!uncertainty.iter().any(|u| u == NOTE), "{uncertainty:?}");

    let held = reservations(&sb, &id);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["runner"], "grok");
    assert_eq!(held[0]["estimate"], 0.0);
    assert_eq!(held[0]["root"], id.as_str());

    let events = reserved(&sb, &id);
    assert_eq!(events.len(), 2, "{events:?}");
    for event in &events {
        assert_eq!(event["attempt"], 1);
        assert_eq!(event["runner"], "grok");
        assert_eq!(event["model"], json!({"kind": "executor-default"}));
        assert_eq!(event["engine"], decision["engine"]);
    }
    // The launch-time resolve reads the status again, so only the last event carries the hash of
    // the request the stored decision answers.
    assert_eq!(events[1]["inputHash"], decision["inputHash"]);
    // The dashboard's reader sees the decision.
    let tree = ok(&sb, &service, "dispatch.tree", json!({"id": id}));
    let node = &tree["nodes"][0];
    assert_eq!(
        node["decisions"][0]["selectedCandidateId"], candidates[1],
        "{tree}"
    );
    drop(service);
    no_service_manager_call(&sb);
}

/// G2: the engine fails, under the ladder fallback. A refusal the engine cannot honour (an
/// unknown id), an error reply, a crash and a call that outlasts the timer each fail the
/// decision; the ladder then picks codex and the decision says what it fell back from.
#[test]
fn g2_a_failing_engine_falls_back_to_the_ladder() {
    for (name, reason) in [
        ("unknown", "invalid"),
        ("garbage", "invalid"),
        ("error", "invalid"),
        ("die", "invalid"),
        ("slow", "timeout"),
    ] {
        let timeout = if name == "slow" {
            "  timeoutMs: 1500\n"
        } else {
            ""
        };
        let extra = dispatch("ladder", "").replace("  timeoutMs: 3000\n", timeout);
        let (sb, _dir) = sandbox(&extra, name);
        let service = serve(&sb);
        let id = managed(&sb, &service);
        assert!(
            sb.wait_until(WAIT, || launched(&sb, &id) == 1),
            "{name}: never launched"
        );
        assert_eq!(task(&sb, &service, &id)["executor"], "codex", "{name}");
        let rows = decisions(&sb, &id);
        assert_eq!(rows.len(), 1, "{name}");
        assert_eq!(rows[0]["engine"]["id"], "ladder", "{name}: {}", rows[0]);
        // The row is the launch-time resolve's, the second call: a plugin that crashed on the
        // first may still be restarting and answer that one late.
        let fallback = &rows[0]["fallback"];
        assert_eq!(fallback["from"], format!("plugin:{ID}"), "{name}");
        let reasons = if name == "die" {
            vec!["invalid", "timeout"]
        } else {
            vec![reason]
        };
        assert!(
            reasons.iter().any(|r| fallback["reason"] == *r),
            "{name}: {fallback}"
        );
        assert_eq!(rows[0]["validation"], "valid", "{name}");
        assert_eq!(reserved(&sb, &id).len(), 2, "{name}");
        drop(service);
        no_service_manager_call(&sb);
    }
}

/// G3: the engine fails with no fallback (`engineFallback: queue`, the closed form: the plugin
/// alone decides). Nothing is reserved or launched and nothing is decided by anyone else; the
/// task waits and is asked again, or fails when `onNoMatch` says so. A valid no-match answer
/// is the same.
#[test]
fn g3_a_failing_engine_without_a_fallback_queues_or_fails_the_task() {
    for name in ["unknown", "garbage", "error", "die", "slow", "nomatch"] {
        let (sb, dir) = sandbox(&dispatch("queue", ""), name);
        let service = serve(&sb);
        let id = managed(&sb, &service);
        assert!(
            sb.wait_until(WAIT, || task(&sb, &service, &id)["queue"]["reason"]
                == "waiting_retry"),
            "{name}: {}",
            task(&sb, &service, &id)
        );
        let t = task(&sb, &service, &id);
        assert_eq!(t["state"], "queued", "{name}: {t}");
        assert_eq!(
            t["queue"]["detail"], "Waiting for dispatch capacity or dependencies",
            "{name}"
        );
        assert!(t["queue"]["nextAt"].as_f64().unwrap() > t["queue"]["since"].as_f64().unwrap());
        assert_eq!(launched(&sb, &id), 0, "{name}");
        assert!(decisions(&sb, &id).is_empty(), "{name}");
        assert!(reservations(&sb, &id).is_empty(), "{name}");
        assert!(reserved(&sb, &id).is_empty(), "{name}");
        assert!(calls(&dir) >= 1, "{name}");
        drop(service);
        no_service_manager_call(&sb);
    }
    // TypeScript has no separate error path for a broken engine: the preview carries no
    // proposal and `onNoMatch` decides, so `fail` fails the task whatever broke.
    for name in ["unknown", "garbage", "error", "die", "slow"] {
        let (sb, _dir) = sandbox(&dispatch("queue", "  onNoMatch: fail\n"), name);
        let service = serve(&sb);
        let id = managed(&sb, &service);
        assert!(
            sb.wait_until(WAIT, || task(&sb, &service, &id)["state"] == "failed"),
            "{name}: {}",
            task(&sb, &service, &id)
        );
        let t = task(&sb, &service, &id);
        assert_eq!(
            t["summary"], "No dispatch candidate satisfies policy",
            "{name}: {t}"
        );
        assert_eq!(launched(&sb, &id), 0, "{name}");
        assert!(decisions(&sb, &id).is_empty(), "{name}");
    }
}

/// G4: the launch-time resolve changes the decision. The plugin names grok first and codex when
/// asked again: the reservation for grok is released, the task goes back to the queue, and the
/// next pass reserves and launches codex. The decision row holds the last choice.
#[test]
fn g4_a_revalidation_that_changes_the_decision_picks_again() {
    let (sb, dir) = sandbox(&dispatch("queue", ""), "flip");
    let service = serve(&sb);
    let id = managed(&sb, &service);
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id) == 1),
        "never launched"
    );
    assert_eq!(launches(&sb).len(), 1, "launched once");
    assert_eq!(task(&sb, &service, &id)["executor"], "codex");
    assert_eq!(
        calls(&dir),
        4,
        "resolve, resolve again, resolve, resolve again"
    );
    let candidates = candidate_ids(&sent(&dir));
    let rows = decisions(&sb, &id);
    assert_eq!(rows.len(), 1, "one row for attempt 1: {rows:?}");
    assert_eq!(rows[0]["selectedCandidateId"], candidates[0]);
    let events = reserved(&sb, &id);
    let runners: Vec<&str> = events
        .iter()
        .map(|e| e["runner"].as_str().unwrap())
        .collect();
    assert_eq!(runners, ["grok", "codex", "codex"], "{events:?}");
    let held = reservations(&sb, &id);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["runner"], "codex");
}

/// G5: a retry never offers a candidate the task already ran. Attempt 1 runs the plugin's first
/// choice; the task then comes back as `settle` leaves a limit hit (queued, `fallbackPending`,
/// the attempt recorded); the plugin is sent a request without the tried candidate and its
/// next choice runs as attempt 2, with a decision row of its own.
#[test]
fn g5_a_retry_leaves_out_the_candidates_already_tried() {
    let (sb, dir) = sandbox(&dispatch("queue", ""), "first");
    let service = serve(&sb);
    let id = managed(&sb, &service);
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id) == 1),
        "never launched"
    );
    let first = decisions(&sb, &id)[0]["selectedCandidateId"].clone();
    assert_eq!(task(&sb, &service, &id)["executor"], "codex");
    // The attempt hit a limit: what `settle` writes before the drain looks again.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
    state
        .tasks
        .update_current(&id, now, |t| {
            t["state"] = json!("queued");
            t["queue"] = json!({"reason": "no_slot", "since": now});
            t["fallbackPending"] = json!(true);
            t["attempts"] = json!([{"executor": "codex", "model": null, "startedAt": now - 5.0,
                "endedAt": now, "exitCode": 1, "timedOut": false, "limitHit": true}]);
            if let Some(map) = t.as_object_mut() {
                for key in ["executor", "run", "runnerPid"] {
                    map.remove(key);
                }
            }
            Ok(())
        })
        .unwrap();
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id) == 2),
        "never retried"
    );
    assert_eq!(launches(&sb)[1]["executor"], "grok");
    let request = sent(&dir);
    let offered = candidate_ids(&request);
    assert_eq!(offered.len(), 1, "{request}");
    assert!(
        !offered.contains(&first),
        "{offered:?} offers the tried {first}"
    );
    let rows = decisions(&sb, &id);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1]["selectedCandidateId"], offered[0]);
    let events = reserved(&sb, &id);
    assert_eq!(events.last().unwrap()["attempt"], 2, "{events:?}");
    assert_eq!(events.last().unwrap()["runner"], "grok");
    drop(service);
    no_service_manager_call(&sb);
}

/// G6: a route policy cannot be sidestepped by the engine: with the plugin ranking a runner the
/// project allowlist does not name, the task is still limited to the project's executors.
#[test]
fn g6_a_project_allowlist_still_bounds_the_engines_choice() {
    let (sb, dir) = sandbox(&dispatch("queue", ""), "last");
    let service = serve(&sb);
    let repo = sb.repo().display().to_string();
    ok(
        &sb,
        &service,
        "project.strategy.set",
        json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
    );
    let id = managed(&sb, &service);
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id) == 1),
        "never launched"
    );
    assert_eq!(task(&sb, &service, &id)["executor"], "codex");
    let offered = candidate_ids(&sent(&dir));
    assert_eq!(offered.len(), 1, "grok is not offered: {offered:?}");
}

/// An OpenAI-compatible endpoint the `ollama` classifier adapter asks: every request is
/// answered by its question (`task_kind`: the kind `kind`; `difficulty`: `score`), or answered
/// late (`hang`) or with a 500 (`fail`). `asked` counts the requests.
struct Classifier {
    url: String,
    asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn classifier(kind: &'static str, score: f64, how: &'static str) -> Classifier {
    use std::io::{Read, Write};
    use std::sync::{Arc, atomic::AtomicUsize, atomic::Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                let mut data = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .to_ascii_lowercase()
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                            .unwrap_or(0usize);
                        if body.len() >= length {
                            break;
                        }
                    }
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let body = String::from_utf8_lossy(&data).into_owned();
                if how == "hang" {
                    std::thread::sleep(Duration::from_secs(4));
                }
                let content = if body.contains("\"name\":\"difficulty\"") {
                    format!("{{\"score\": {score}, \"confidence\": 0.95}}")
                } else {
                    format!("{{\"choice\": \"{kind}\", \"confidence\": 0.95}}")
                };
                let reply = json!({"choices": [{"message": {"content": content}}]}).to_string();
                let status = if how == "fail" {
                    "500 Internal Server Error"
                } else {
                    "200 OK"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            });
        }
    });
    Classifier { url, asked }
}

/// The `classifier:` section: the adapter asks `url`, and the runner `cheap` is of the cheap tier
/// when the difficulty falls below `max_for_cheap`.
fn classified(c: &Classifier, cheap: &str) -> String {
    let other = if cheap == "codex" { "grok" } else { "codex" };
    format!(
        "classifier:\n  default: ollama\n  timeout_ms: 800\n  decisions:\n    difficulty: {{max_for_cheap: 0.6}}\n  tiers: {{{cheap}: cheap, {other}: capable}}\n  adapters:\n    ollama: {{base_url: \"{}/v1\"}}\n",
        c.url
    )
}

fn logged(sb: &Sandbox, decision: &str, id: &str) -> Vec<Value> {
    fs::read_to_string(sb.pacer_home().join("decisions.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["decision"] == decision && e["task_id"] == id)
        .collect()
}

fn delegated(sb: &Sandbox, service: &Service) -> String {
    ok(
        sb,
        service,
        "task.delegate",
        json!({"goal": "write the changelog entry", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    )["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// H1: `filterExecutors` removes a runner. The difficulty answer (0.2) is below the cheap
/// threshold, so only the capable runners may take the task, and the ladder's first choice
/// (codex, a cheap runner here) is left out. Managed and plain work both ask it, once.
#[test]
fn h1_the_filter_hook_removes_a_runner_for_managed_and_plain_work() {
    for work in ["managed", "plain"] {
        let c = classifier("feature", 0.2, "answer");
        let (sb, _dir) = sandbox(&classified(&c, "codex"), "first");
        let service = sb.serve_ready();
        let id = if work == "managed" {
            managed(&sb, &service)
        } else {
            delegated(&sb, &service)
        };
        assert!(
            sb.wait_until(WAIT, || launched(&sb, &id) == 1),
            "{work} never launched: {}",
            task(&sb, &service, &id)
        );
        assert_eq!(task(&sb, &service, &id)["executor"], "grok", "{work}");
        let asked = logged(&sb, "difficulty", &id);
        assert_eq!(
            asked.len(),
            1,
            "{work}: asked once, not on every tick: {asked:?}"
        );
        assert_eq!(asked[0]["adapter"], "ollama");
        assert_eq!(asked[0]["acted_on"], true);
        assert_eq!(asked[0]["fallback"], false);
        drop(service);
        no_service_manager_call(&sb);
    }
}

/// H2: `taskKind` changes the kind. The goal has no kind; the classifier says `performance`,
/// and the routing rule for that kind puts grok first. The decision is logged once, as acted on.
#[test]
fn h2_the_kind_hook_classifies_a_task_with_no_kind() {
    let c = classifier("performance", 0.9, "answer");
    let strategy = format!(
        "{}{}",
        STRATEGY.replace(
            "routing:\n  - default: [codex, grok]\n",
            "routing:\n  - kinds: [performance]\n    executors: [grok]\n  - default: [codex, grok]\n"
        ),
        classified(&c, "codex")
    );
    let (sb, _dir) = sandbox("", "first");
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let service = sb.serve_ready();
    let id = delegated(&sb, &service);
    assert!(
        sb.wait_until(WAIT, || launched(&sb, &id) == 1),
        "never launched: {}",
        task(&sb, &service, &id)
    );
    assert_eq!(task(&sb, &service, &id)["executor"], "grok");
    let asked = logged(&sb, "task_kind", &id);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["adapter"], "ollama");
    assert_eq!(asked[0]["acted_on"], true);
    drop(service);
    no_service_manager_call(&sb);
}

/// H3: a hook that times out or fails leaves the ranking as it was, and says so in the log: the
/// answer falls back to the rules (kind) and the difficulty to its rules score (0.7 for no
/// kind, above the threshold), so codex, the ladder's first choice, still takes the task.
#[test]
fn h3_a_hook_that_times_out_or_fails_leaves_the_ranking_alone() {
    for (how, work) in [
        ("hang", "managed"),
        ("hang", "plain"),
        ("fail", "managed"),
        ("fail", "plain"),
    ] {
        let c = classifier("performance", 0.1, how);
        let (sb, _dir) = sandbox(&classified(&c, "codex"), "first");
        let service = sb.serve_ready();
        let id = if work == "managed" {
            managed(&sb, &service)
        } else {
            delegated(&sb, &service)
        };
        assert!(
            sb.wait_until(WAIT, || launched(&sb, &id) == 1),
            "{how} {work}: never launched: {}",
            task(&sb, &service, &id)
        );
        assert_eq!(
            task(&sb, &service, &id)["executor"],
            "codex",
            "{how} {work}"
        );
        let asked = logged(&sb, "difficulty", &id);
        assert_eq!(asked.len(), 1, "{how} {work}: {asked:?}");
        assert_eq!(asked[0]["fallback"], true, "{how} {work}: {}", asked[0]);
        assert_eq!(asked[0]["fallback_from"], "ollama", "{how} {work}");
        assert_eq!(asked[0]["adapter"], "rules", "{how} {work}");
        assert!(c.asked.load(std::sync::atomic::Ordering::SeqCst) >= 1);
        drop(service);
        no_service_manager_call(&sb);
    }
}

const CLASSIFIER_ID: &str = "fx-classifier";

/// A classifier plugin for the `ollama` adapter: `classifier.ask` answers the kind named in
/// `kind` and the score in `score`, or not at all (`slow`) or by dying (`die`), as `mode` says.
const CLASSIFY_DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"classifier\"]}";;
    *'"method":"classifier.ask"'*)
      echo x >> calls.txt
      case "$(cat mode)" in slow) continue;; die) exit 3;; esac
      case "$line" in
        *'"id":"difficulty"'*) reply "$id" "{\"value\":$(cat score),\"confidence\":0.95,\"latencyMs\":1}";;
        *) reply "$id" "{\"value\":\"$(cat kind)\",\"confidence\":0.95,\"latencyMs\":1}";;
      esac;;
    *) reply "$id" '{}';;
  esac
done
"#;

fn install_classifier(sb: &Sandbox, mode: &str) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(CLASSIFIER_ID);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": CLASSIFIER_ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}], "contributes": {"classifier": {"adapters": ["ollama"]}}
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), CLASSIFY_DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("mode"), mode).unwrap();
    fs::write(dir.join("kind"), "performance").unwrap();
    fs::write(dir.join("score"), "0.2").unwrap();
    dir
}

/// The strategy of H2 with the built-in adapter pointed at an address nothing listens on, so
/// only a plugin can answer `performance`.
fn plugin_classified() -> (String, Classifier) {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let c = Classifier {
        url: format!("http://{}", dead.local_addr().unwrap()),
        asked: Default::default(),
    };
    drop(dead);
    let strategy = format!(
        "{}{}",
        STRATEGY.replace(
            "routing:\n  - default: [codex, grok]\n",
            "routing:\n  - kinds: [performance]\n    executors: [grok]\n  - default: [codex, grok]\n"
        ),
        classified(&c, "codex")
    );
    (strategy, c)
}

/// I1 to I4: a plugin that provides the `ollama` classifier adapter is asked, under its grant
/// and the call's deadline. Answering, it decides the kind (`performance`, so grok). Disabled,
/// not granted, too slow or dead, it is not the answer and codex takes the task. The bundled
/// `pacer-classify` comes first in `find`, so the plugin is asked only with that row off; then
/// the rules have no provider either, and a failed ask decides (and logs) nothing.
#[test]
fn i1_to_i4_a_classifier_plugin_answers_and_a_missing_one_falls_back() {
    for (case, mode, enable, disable) in [
        ("answers", "ok", true, false),
        ("disabled", "ok", true, true),
        ("not granted", "ok", false, false),
        ("times out", "slow", true, false),
        ("crashes", "die", true, false),
    ] {
        let (mut strategy, _c) = plugin_classified();
        let bundle_off = enable && !disable;
        if bundle_off {
            strategy.push_str("plugins:\n  disabled: [pacer-classify]\n");
        }
        let (sb, _engine) = sandbox("", "first");
        fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
        let dir = install_classifier(&sb, mode);
        let service = sb.serve_ready();
        if enable {
            ok(
                &sb,
                &service,
                "plugin.enable",
                json!({"id": CLASSIFIER_ID, "grant": true}),
            );
        }
        if disable {
            ok(
                &sb,
                &service,
                "plugin.disable",
                json!({"id": CLASSIFIER_ID}),
            );
        }
        let id = delegated(&sb, &service);
        assert!(
            sb.wait_until(WAIT, || launched(&sb, &id) == 1),
            "{case}: never launched: {}",
            task(&sb, &service, &id)
        );
        let kind = logged(&sb, "task_kind", &id);
        let entries = usize::from(!bundle_off || case == "answers");
        assert_eq!(kind.len(), entries, "{case}: {kind:?}");
        if case == "answers" {
            assert_eq!(task(&sb, &service, &id)["executor"], "grok", "{case}");
            assert_eq!(kind[0]["adapter"], "ollama", "{case}: {}", kind[0]);
            assert_eq!(kind[0]["fallback"], false, "{case}");
            assert!(calls(&dir) >= 1, "{case}");
        } else {
            assert_eq!(task(&sb, &service, &id)["executor"], "codex", "{case}");
            for entry in &kind {
                assert_eq!(entry["fallback"], true, "{case}: {entry}");
                assert_eq!(entry["fallback_from"], "ollama", "{case}");
                assert_eq!(entry["adapter"], "rules", "{case}");
            }
            let asked = calls(&dir);
            if matches!(case, "disabled" | "not granted") {
                assert_eq!(asked, 0, "{case}: the plugin was asked");
            } else {
                assert!(asked >= 1, "{case}: the plugin was never asked");
            }
        }
        drop(service);
        no_service_manager_call(&sb);
    }
}
