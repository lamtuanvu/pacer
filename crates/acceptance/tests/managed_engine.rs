#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! M3 A3b scenarios: a managed (work-node) task is routed by the decision engine the strategy
//! names, with the TypeScript core off (`resolveTaskDispatch` and `reserveDispatch` ported into
//! the native drain). The queue drain reserves the task and the `test-seams` launcher records
//! the launch. The engine is the A3 fixture: a `/bin/sh` plugin in the sandbox's own
//! `PACER_HOME` whose `mode` file says what it answers. Stub agents only; nothing here touches
//! an installed plugin or the real home.
//!
//! A new managed root is strict. The native resolve does not yet judge runners by native-control
//! enforcement (`ENFORCE_STRICT_AT_RESOLVE`), so the stub runners need no certificate.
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

/// A strict managed root, submitted while the drain is paused so the engine plugin is granted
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
        assert_eq!(event["inputHash"], decision["inputHash"]);
    }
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
    for name in ["unknown", "error", "die", "nomatch"] {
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
    let (sb, _dir) = sandbox(&dispatch("queue", "  onNoMatch: fail\n"), "unknown");
    let service = serve(&sb);
    let id = managed(&sb, &service);
    assert!(
        sb.wait_until(WAIT, || task(&sb, &service, &id)["state"] == "failed"),
        "{}",
        task(&sb, &service, &id)
    );
    let t = task(&sb, &service, &id);
    assert_eq!(
        t["summary"], "No dispatch candidate satisfies policy",
        "{t}"
    );
    assert_eq!(launched(&sb, &id), 0);
    assert!(decisions(&sb, &id).is_empty());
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
