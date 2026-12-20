#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A3c scenarios: strict delegation enforcement with the TypeScript core off. A strict
//! managed task launches only on a certificate read at the launch, with
//! `PACER_ENFORCEMENT_MODE`, a guard failure marker and the strict Claude settings; any doubt
//! queues it, or runs a human root unmanaged, and nothing starts. The agent is the protocol
//! stub Claude. The certificate comes from the host's own canary (`pacer dispatch probe`): the
//! stub runs the strict settings' real `pacer guard` hook and reports its denial. Nothing here
//! touches a real install, home or agent.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_lifecycle::AdmissionState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(60);
const UNVERIFIED: &str = "Native subagent control has not been verified";

/// A sandbox with the stub Claude on `PATH` (its launches are logged) and a service that
/// really launches. Nothing is certified yet.
fn prepare(strategy: &str) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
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
    let scenario = Scenario {
        turns: vec![vec![Act::text("done"), Act::ok("done")]],
        ..Scenario::default()
    };
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*|*--version*) PACER_STUB_LOG='{}' PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            sb.scratch("claude-log").join("log.jsonl").display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    sb
}

fn running(strategy: &str) -> (Sandbox, Service) {
    let mut sb = prepare(strategy);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service)
}

fn certify(sb: &Sandbox, service: &Service) {
    let out = sb.certify(service, "claude-code");
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
}

/// What the agent saw on its launches, one entry per launch (a canary is not one).
fn launches(sb: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sb.scratch("claude-log").join("log.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["argv"].is_array())
        .collect()
}

fn json_of(out: &pacer_acceptance::Output) -> Value {
    serde_json::from_str(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {} / {}", out.stdout, out.stderr))
}

fn submit(sb: &Sandbox) -> String {
    submit_goal(sb, "write a note")
}

fn submit_goal(sb: &Sandbox, goal: &str) -> String {
    let repo = sb.repo().to_string_lossy().into_owned();
    let out = sb.cli(&["dispatch", "submit", "--repo", &repo, "--goal", goal]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    json_of(&out)["task_id"].as_str().unwrap().to_owned()
}

fn task(sb: &Sandbox, id: &str) -> Value {
    AdmissionState::open(&sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap()
}

fn work_exists(sb: &Sandbox, id: &str) -> bool {
    AdmissionState::open(&sb.pacer_home())
        .unwrap()
        .work(id)
        .unwrap()
        .is_some()
}

fn rows(sb: &Sandbox, sql: &str, id: &str) -> Vec<Value> {
    let mut state = AdmissionState::open(&sb.pacer_home()).unwrap();
    let db = state.tasks.connection().unwrap();
    let mut statement = db.prepare(sql).unwrap();
    statement
        .query_map([id], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|data| serde_json::from_str(&data.unwrap()).unwrap())
        .collect()
}

fn events(sb: &Sandbox, id: &str, kind: &str) -> Vec<Value> {
    rows(
        sb,
        &format!("SELECT data FROM work_events WHERE task_id=? AND kind='{kind}' ORDER BY seq"),
        id,
    )
}

/// A strict managed root another agent made (origin `agent`), created while the drain is paused.
///
/// Only the origin is written by hand: no native operation here makes a managed root for another
/// participant with a certified runner. The person's own roots use the real door and terminal paths
/// below (the `userStartedWork` port, A3d).
fn submit_agent(sb: &Sandbox) -> String {
    submit_agent_goal(sb, "write a note")
}

fn submit_agent_goal(sb: &Sandbox, goal: &str) -> String {
    pause(sb);
    let id = submit_goal(sb, goal);
    AdmissionState::open(&sb.pacer_home())
        .unwrap()
        .tasks
        .update_current(&id, 2_000_000_000.0, |t| {
            t["origin"] = json!("agent");
            Ok(())
        })
        .unwrap();
    resume(sb);
    id
}

fn pause(sb: &Sandbox) {
    let home = sb.pacer_home();
    fs::create_dir_all(home.join("state")).unwrap();
    fs::write(
        home.join("state/pause.json"),
        json!({"until": 4_000_000_000.0, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
}

fn resume(sb: &Sandbox) {
    fs::remove_file(sb.pacer_home().join("state/pause.json")).unwrap();
}

/// A person's own delegate, the way the app makes it: over the door with a signed-in session
/// (`X-Pacer-Session`), so the task's origin is `human` and no managed dispatch is asked for.
fn delegate(sb: &Sandbox, service: &Service, goal: &str) -> String {
    let token = "ab".repeat(32);
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash": format!("{:x}", Sha256::digest(token.as_bytes())), "expiresAt": 4102444800.0}])
            .to_string(),
    )
    .unwrap();
    let body = json!({"goal": goal, "repo": sb.repo().to_string_lossy()}).to_string();
    let reply = sb.http_request(
        service,
        "POST",
        "/v3/ops/task.delegate",
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(body.as_bytes()),
    );
    let reply = reply.json();
    let id = reply["result"]["task_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned();
    assert_eq!(task(sb, &id)["origin"], "human");
    id
}

fn wait_for(sb: &Sandbox, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    assert!(
        sb.wait_until(WAIT, || done(&task(sb, id))),
        "task never {what}: {}",
        task(sb, id)
    );
    task(sb, id)
}

#[test]
fn a_certified_runner_launches_strict_work_with_mode_marker_and_settings() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    let id = submit(&sb);
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_eq!(done["executor"], Value::Null);
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    let launch = &launched[0];
    // The attempt runs strict, with the guard's failure marker and its own identity.
    assert_eq!(launch["enforcement_mode"], "strict");
    assert_eq!(launch["enforcement_token"], true);
    assert_eq!(
        launch["failure_marker"],
        sb.pacer_home()
            .join("guard-failures")
            .join(format!("{id}-1"))
            .to_string_lossy()
            .as_ref()
    );
    assert!(sb.pacer_home().join("guard-failures").is_dir());
    assert!(
        !sb.pacer_home()
            .join("guard-failures")
            .join(format!("{id}-1"))
            .exists()
    );
    // The strict Claude settings are on the command line and name the guard on the native
    // subagent tools.
    let argv: Vec<&str> = launch["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let at = argv
        .iter()
        .position(|a| *a == "--settings")
        .expect("--settings");
    let settings = PathBuf::from(argv[at + 1]);
    assert!(
        settings.starts_with(sb.pacer_home().join("runs").join(&id)),
        "{settings:?}"
    );
    let written: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    let hook = &written["hooks"]["PreToolUse"][0];
    assert_eq!(hook["matcher"], "Agent|Task");
    assert!(
        hook["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("guard --planner claude-code"),
        "{written}"
    );
    assert_eq!(
        fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // `enforcement.checked` carries the certificate; the attempt's decision keeps it too.
    let checked = events(&sb, &id, "enforcement.checked");
    assert_eq!(checked.len(), 1, "{checked:?}");
    let data = &checked[0];
    assert_eq!(data["attempt"], 1);
    assert_eq!(data["runner"], "claude-code");
    assert_eq!(data["state"], "certified");
    let certificate = &data["certificate"];
    let mut keys: Vec<&String> = certificate.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "account",
            "adapter",
            "entryPoints",
            "expiresAt",
            "fingerprint",
            "policy",
            "probedAt",
            "version"
        ]
    );
    assert_eq!(certificate["policy"], "strict");
    assert_eq!(certificate["adapter"], "claude-code");
    assert_eq!(certificate["entryPoints"], json!(["Agent", "Task"]));
    assert!(
        certificate["fingerprint"]
            .as_str()
            .is_some_and(|f| f.len() == 64)
    );
    assert!(certificate["expiresAt"].as_f64() > certificate["probedAt"].as_f64());
    let decisions = rows(
        &sb,
        "SELECT data FROM work_decisions WHERE task_id=? ORDER BY attempt",
        &id,
    );
    assert_eq!(decisions[0]["enforcement"], *certificate);
}

#[test]
fn a_persons_delegate_with_a_certified_runner_launches_guarded() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let id = delegate(&sb, &service, "write a note");
    // The task was registered as strict work at creation, before anything launched.
    let node = AdmissionState::open(&sb.pacer_home())
        .unwrap()
        .work(&id)
        .unwrap()
        .expect("a work node");
    assert_eq!(node["options"]["delegationEnforcement"], "strict");
    assert_eq!(node["options"]["allowDelegation"], true);
    assert_eq!(task(&sb, &id)["managedSkip"], Value::Null);
    resume(&sb);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], "strict");
    assert_eq!(launched[0]["enforcement_token"], true);
    assert!(launched[0]["argv"].to_string().contains("--settings"));
    assert_eq!(events(&sb, &id, "enforcement.checked").len(), 1);
}

#[test]
fn a_persons_delegate_with_an_uncertified_runner_runs_plain_and_says_why() {
    let (sb, service) = running(STRATEGY);
    let id = delegate(&sb, &service, "write a note");
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    // Nothing could run it strictly, so it was never registered: plain work, with the reason.
    assert_eq!(done["managedSkip"]["reason"], "unverified");
    let detail = done["managedSkip"]["detail"].as_str().unwrap();
    assert_eq!(detail, format!("claude-code: {UNVERIFIED}"));
    assert!(!work_exists(&sb, &id));
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], Value::Null);
    assert_eq!(launched[0]["enforcement_token"], false);
}

#[test]
fn a_persons_delegate_registers_nothing_when_user_started_grants_are_off() {
    let (sb, service) = running(&format!(
        "{STRATEGY}messaging:\n  grants: {{user_started_tasks: off}}\n"
    ));
    certify(&sb, &service);
    let id = delegate(&sb, &service, "write a note");
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_eq!(done["managedSkip"], Value::Null);
    assert!(!work_exists(&sb, &id));
    assert_eq!(launches(&sb)[0]["enforcement_mode"], Value::Null);
}

#[test]
fn a_persons_root_whose_runner_fails_the_launch_check_runs_unmanaged() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let id = delegate(&sb, &service, "write a note");
    assert!(
        work_exists(&sb, &id),
        "registered on the stored certificate"
    );
    // The runner's binary is not the one that was certified: the launch check refuses it.
    let claude = sb.stubs_dir().join("claude");
    let mut script = fs::read_to_string(&claude).unwrap();
    script.push_str("# a different build\n");
    fs::write(&claude, script).unwrap();
    resume(&sb);
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    // No strict route existed and the root had no child: it ran as plain work, and says why.
    assert_eq!(done["managedSkip"]["reason"], "refused");
    let detail = done["managedSkip"]["detail"].as_str().unwrap();
    assert!(detail.starts_with("claude-code: "), "{detail}");
    assert!(!work_exists(&sb, &id), "the work node is gone");
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], Value::Null);
    assert_eq!(launched[0]["enforcement_token"], false);
    assert!(!launched[0]["argv"].to_string().contains("--settings"));
}

#[test]
fn an_uncertified_runner_queues_other_strict_work_with_the_reason_and_launches_nothing() {
    let (sb, _service) = running(STRATEGY);
    let id = submit_agent(&sb);
    let waiting = wait_for(&sb, &id, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert_eq!(waiting["state"], "queued");
    assert_eq!(
        waiting["queue"]["detail"],
        format!("claude-code: {UNVERIFIED}")
    );
    assert!(
        work_exists(&sb, &id),
        "work other people made is never unmanaged"
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert!(launches(&sb).is_empty());
    assert_eq!(task(&sb, &id)["state"], "queued");
}

#[test]
fn forged_or_unreadable_evidence_is_refused_at_the_launch() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    let forge = |sql: &str| {
        let mut state = AdmissionState::open(&sb.pacer_home()).unwrap();
        state.tasks.connection().unwrap().execute(sql, []).unwrap();
    };
    // Evidence the host cannot read: the fingerprint still matches, so the resolve lets the
    // runner through and the launch check refuses it.
    forge("UPDATE enforcement_certificates SET evidence='not json'");
    let id = submit_agent(&sb);
    let waiting = wait_for(&sb, &id, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert_eq!(
        waiting["queue"]["detail"],
        "Native subagent control unverified for claude-code: Native subagent control evidence is unreadable"
    );
    assert!(events(&sb, &id, "enforcement.checked").is_empty());
    // A fingerprint that is not this runner's: stale before the engine is even asked.
    forge("UPDATE enforcement_certificates SET fingerprint='forged'");
    let second = submit_agent_goal(&sb, "write a second note");
    let waiting = wait_for(&sb, &second, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert_eq!(
        waiting["queue"]["detail"],
        "claude-code: Executor or native control configuration changed"
    );
    // A certificate that expired.
    forge("UPDATE enforcement_certificates SET expires=1");
    let third = submit_agent_goal(&sb, "write a third note");
    let waiting = wait_for(&sb, &third, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert_eq!(
        waiting["queue"]["detail"],
        "claude-code: Native subagent control verification expired"
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert!(launches(&sb).is_empty(), "nothing was launched");
}

#[test]
fn a_changed_cli_makes_the_certificate_stale() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    // The runner's binary is not the one that was certified.
    let claude = sb.stubs_dir().join("claude");
    let mut script = fs::read_to_string(&claude).unwrap();
    script.push_str("# a different build\n");
    fs::write(&claude, script).unwrap();
    let id = submit_agent(&sb);
    let waiting = wait_for(&sb, &id, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert_eq!(
        waiting["queue"]["detail"],
        "claude-code: Executor or native control configuration changed"
    );
    assert!(launches(&sb).is_empty());
}

#[test]
fn a_runner_declared_interactive_runs_headless_and_is_certified_like_any_other() {
    // R38: every native attempt is a structured headless launch, so the `session: interactive`
    // refusal of the PTY era has nothing to refuse (see `m3-a3c-divergences.md`).
    let strategy = STRATEGY.replace("claude-code: {}", "claude-code: {session: interactive}");
    let (sb, service) = running(&strategy);
    certify(&sb, &service);
    let id = submit(&sb);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], "strict");
}

// ---- a plugin engine --------------------------------------------------------------------

const ID: &str = "fx-strict-engine";
const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"decision\"]}";;
    *'"method":"decision.decide"'*)
      printf '%s\n' "$line" > last.txt
      echo x >> calls.txt
      last=$(printf '%s' "$line" | grep -o '"id":"\[[^]]*\]"' | tail -1 | cut -d: -f2-)
      if [ -z "$last" ]; then
        reply "$id" '{"state":"no-match","reason":"nothing fits","skipped":[]}'
      else
        reply "$id" "{\"state\":\"ranked\",\"choices\":[{\"id\":$last,\"factors\":[1],\"reason\":\"stub\"}],\"step\":\"stub\",\"skipped\":[]}"
      fi;;
    *) reply "$id" '{}';;
  esac
done
"#;

fn install_engine(sb: &Sandbox) -> PathBuf {
    install_driver(sb, DRIVER)
}

fn install_driver(sb: &Sandbox, driver: &str) -> PathBuf {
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
    fs::write(dir.join("run.sh"), driver).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn engine_strategy() -> String {
    format!(
        "{STRATEGY}dispatch:\n  engine: plugin:{ID}\n  engineFallback: queue\n  timeoutMs: 3000\n"
    )
}

fn grant(sb: &Sandbox, service: &Service) {
    let reply = sb.http(service, "plugin.enable", json!({"id": ID, "grant": true}));
    assert_eq!(reply.status, 200, "{}", reply.body);
}

#[test]
fn a_plugin_engine_is_never_offered_an_uncertified_runner_and_launches_strict_work_once_certified()
{
    let mut sb = prepare(&engine_strategy());
    let dir = install_engine(&sb);
    let service = sb.serve_ready();
    sb.set_env("PACER_PORT", &service.port.to_string());
    grant(&sb, &service);
    // Uncertified: the engine has no candidate to pick, so its choice cannot launch anything.
    let id = submit_agent(&sb);
    let waiting = wait_for(&sb, &id, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert!(
        waiting["queue"]["detail"]
            .as_str()
            .unwrap()
            .contains(UNVERIFIED),
        "{waiting}"
    );
    assert!(launches(&sb).is_empty());
    certify(&sb, &service);
    // Certified: the runner is a candidate, the engine picks it, and it launches strict.
    let again = submit_goal(&sb, "write another note");
    wait_for(&sb, &again, "finished", |t| t["state"] == "done");
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], "strict");
    assert_eq!(events(&sb, &again, "enforcement.checked").len(), 1);
    assert!(
        fs::read_to_string(dir.join("calls.txt"))
            .unwrap()
            .lines()
            .count()
            >= 1
    );
}

/// An engine that answers every decision with something that is not an answer (G2's `garbage`).
const FAILING: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"decision\"]}";;
    *'"method":"decision.decide"'*) reply "$id" '"garbage"';;
    *) reply "$id" '{}';;
  esac
done
"#;

#[test]
fn g2_strict_a_failing_engine_falls_back_to_the_ladder_and_still_launches_strict() {
    let strategy = format!(
        "{STRATEGY}dispatch:\n  engine: plugin:{ID}\n  engineFallback: ladder\n  timeoutMs: 3000\n"
    );
    let mut sb = prepare(&strategy);
    install_driver(&sb, FAILING);
    let service = sb.serve_ready();
    sb.set_env("PACER_PORT", &service.port.to_string());
    grant(&sb, &service);
    certify(&sb, &service);
    let id = submit(&sb);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], "strict");
    assert_eq!(launched[0]["enforcement_token"], true);
    let decisions = rows(
        &sb,
        "SELECT data FROM work_decisions WHERE task_id=? ORDER BY attempt",
        &id,
    );
    assert_eq!(decisions[0]["engine"]["id"], "ladder", "{}", decisions[0]);
    assert_eq!(decisions[0]["fallback"]["from"], format!("plugin:{ID}"));
    // The evidence is on the decision the ladder made, and the event says certified.
    assert_eq!(decisions[0]["enforcement"]["policy"], "strict");
    assert_eq!(events(&sb, &id, "enforcement.checked").len(), 1);
}

// ---- who counts as a person --------------------------------------------------------------

fn delegate_args<'a>(repo: &'a str, goal: &'a str) -> Vec<&'a str> {
    vec!["delegate", "--goal", goal, "--repo", repo]
}

fn first_word(out: &pacer_acceptance::Output) -> String {
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    out.stdout.split_whitespace().next().unwrap().to_owned()
}

#[test]
fn a_person_at_a_terminal_delegates_as_the_human_and_launches_guarded() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let repo = sb.repo().to_string_lossy().into_owned();
    // A terminal on stdin is the local human signal (`localHuman`).
    let id = first_word(&sb.cli_tty(&delegate_args(&repo, "write a note"), ""));
    assert_eq!(task(&sb, &id)["origin"], "human");
    assert!(
        work_exists(&sb, &id),
        "a person's terminal task is user-started work"
    );
    resume(&sb);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    let launched = launches(&sb);
    assert_eq!(launched.len(), 1, "{launched:?}");
    assert_eq!(launched[0]["enforcement_mode"], "strict");
}

#[test]
fn a_script_or_an_agent_never_delegates_as_the_human() {
    let (mut sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let repo = sb.repo().to_string_lossy().into_owned();
    // No terminal: an unnamed local caller.
    let plain = first_word(&sb.cli(&delegate_args(&repo, "a script's note")));
    assert_eq!(task(&sb, &plain)["origin"], "external:local");
    assert!(!work_exists(&sb, &plain));
    assert_eq!(task(&sb, &plain)["managedSkip"], Value::Null);
    // A terminal in a planner session is the planner, not the person.
    sb.set_env("PACER_PLANNER_SESSION", "claude-code:abc123");
    let planner = first_word(&sb.cli_tty(&delegate_args(&repo, "a planner's note"), ""));
    assert_ne!(task(&sb, &planner)["origin"], "human");
    assert!(!work_exists(&sb, &planner));
    // A terminal holding a work grant (or an enforcement identity) is refused or is not human.
    sb.set_env("PACER_PLANNER_SESSION", "");
    sb.set_env("PACER_WORK_GRANT", &format!("pwg_{}", "0".repeat(64)));
    let granted = sb.cli_tty(&delegate_args(&repo, "a grant's note"), "");
    if granted.code == 0 {
        let id = first_word(&granted);
        assert_ne!(task(&sb, &id)["origin"], "human");
        assert!(!work_exists(&sb, &id));
    }
    resume(&sb);
}

#[test]
fn the_door_gives_the_human_only_to_a_valid_session_on_delegate() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let repo = sb.repo().to_string_lossy().into_owned();
    let send = |goal: &str, headers: &[(&str, &str)]| {
        let mut all = vec![("content-type", "application/json")];
        all.extend_from_slice(headers);
        let body = json!({"goal": goal, "repo": repo}).to_string();
        let reply = sb.http_request(
            &service,
            "POST",
            "/v3/ops/task.delegate",
            &all,
            Some(body.as_bytes()),
        );
        reply.json()["result"]["task_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{}", reply.body))
            .to_owned()
    };
    // The owner bearer alone: an unnamed local caller.
    let bare = send("bearer only", &[]);
    assert_eq!(task(&sb, &bare)["origin"], "external:local");
    assert!(!work_exists(&sb, &bare));
    // A session header that names no session the service issued.
    let unknown = send("unknown session", &[("x-pacer-session", &"cd".repeat(32))]);
    assert_ne!(task(&sb, &unknown)["origin"], "human");
    assert!(!work_exists(&sb, &unknown));
    // A header that is not 64 hex digits.
    let malformed = send("malformed session", &[("x-pacer-session", "human")]);
    assert_ne!(task(&sb, &malformed)["origin"], "human");
    assert!(!work_exists(&sb, &malformed));
    // A planner header is read for messages only.
    let planner = send(
        "planner header",
        &[("x-pacer-planner-session", "claude-code:abc123")],
    );
    assert_ne!(task(&sb, &planner)["origin"], "human");
    assert!(!work_exists(&sb, &planner));
    // A grant bearer is not the owner bearer.
    let granted = sb.http_with_token(
        &service,
        &format!("pwg_{}", "0".repeat(64)),
        "task.delegate",
        json!({"goal": "grant bearer", "repo": repo}),
    );
    assert_ne!(granted.status, 200, "{}", granted.body);
    // `task.retry_all` takes no origin from the caller: it is never the human either.
    let retry = sb.http_request(
        &service,
        "POST",
        "/v3/ops/task.retry_all",
        &[("content-type", "application/json")],
        Some(b"{}"),
    );
    assert!(
        !retry.body.contains("\"origin\":\"human\""),
        "{}",
        retry.body
    );
    resume(&sb);
}
