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
    let mut sb = Sandbox::new(Opts::core_off());
    // An endpoint account's key: the stub ends at once if the canary or an attempt gets it.
    sb.set_env("PACER_KEY_OTHER", "sk-another-accounts-key-000");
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
            "#!/bin/sh\ncase \"$*\" in *--version*) ;; *) [ -z \"$PACER_KEY_OTHER\" ] || exit 97 ;; esac\ncase \"$*\" in\n  *stream-json*|*--version*) PACER_STUB_LOG='{}' PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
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
    AdmissionState::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap()
}

fn work_exists(sb: &Sandbox, id: &str) -> bool {
    AdmissionState::open(sb.pacer_home())
        .unwrap()
        .work(id)
        .unwrap()
        .is_some()
}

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
    AdmissionState::open(sb.pacer_home())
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

/// A call the way the app's person makes it: over the door with a signed-in session
/// (`X-Pacer-Session`).
fn as_person(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let token = "ab".repeat(32);
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash": format!("{:x}", Sha256::digest(token.as_bytes())), "expiresAt": 4102444800.0}])
            .to_string(),
    )
    .unwrap();
    sb.http_request(
        service,
        "POST",
        &format!("/v3/ops/{op}"),
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(params.to_string().as_bytes()),
    )
    .json()
}

/// A person's own delegate from the app: the task's origin is `human` and no managed dispatch is
/// asked for.
fn delegate(sb: &Sandbox, service: &Service, goal: &str) -> String {
    let params = json!({"goal": goal, "repo": sb.repo().to_string_lossy()});
    let reply = as_person(sb, service, "task.delegate", params);
    let id = reply["result"]["task_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned();
    assert_eq!(task(sb, &id)["origin"], "human");
    id
}

/// What the stub Claude plays from its next launch on.
fn play(sb: &Sandbox, turn: Vec<Act>) {
    let scenario = Scenario {
        turns: vec![turn],
        ..Scenario::default()
    };
    fs::write(
        sb.scratch("claude-scenario").join("scenario.json"),
        scenario.to_json().to_string(),
    )
    .unwrap();
}

/// Every launch so far ran strict, `count` of them, each on evidence of its own.
fn assert_all_guarded(sb: &Sandbox, id: &str, count: usize) {
    let launched = launches(sb);
    assert_eq!(launched.len(), count, "{launched:?}");
    for launch in &launched {
        assert_eq!(launch["enforcement_mode"], "strict", "{launch}");
        assert_eq!(launch["enforcement_token"], true, "{launch}");
        assert!(launch["argv"].to_string().contains("--settings"));
    }
    let checked = events(sb, id, "enforcement.checked");
    let attempts: Vec<_> = checked.iter().map(|e| e["attempt"].as_u64()).collect();
    let want: Vec<_> = (1..=count as u64).map(Some).collect();
    assert_eq!(attempts, want, "{checked:?}");
    let node = AdmissionState::open(sb.pacer_home())
        .unwrap()
        .work(id)
        .unwrap()
        .expect("still managed work");
    assert_eq!(node["options"]["delegationEnforcement"], "strict");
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
    let node = AdmissionState::open(sb.pacer_home())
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

/// What the drain reads as the machine's memory pressure (a test seam).
fn pressure(sb: &Sandbox, level: u8) {
    let signals = json!({"pressure": level}).to_string();
    fs::write(sb.pacer_home().join(".test-machine.json"), signals).unwrap();
}

#[test]
fn a_persons_root_refused_in_a_machine_hold_waits_can_be_stopped_and_launches_guarded_after() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let id = delegate(&sb, &service, "write a note");
    let other = delegate(&sb, &service, "write another note");
    // The check refuses the runner while the machine is held, so the engine leaves it out.
    let claude = sb.stubs_dir().join("claude");
    let certified = sb.stubs_dir().join("claude.certified");
    fs::rename(&claude, &certified).unwrap();
    fs::copy(&certified, &claude).unwrap();
    let script = fs::read_to_string(&claude).unwrap() + "# a different build\n";
    fs::write(&claude, script).unwrap();
    pressure(&sb, 4);
    resume(&sb);
    for id in [&id, &other] {
        let held = wait_for(&sb, id, "held", |t| {
            t["queue"]["detail"]
                .as_str()
                .is_some_and(|d| d.starts_with("this machine waits: "))
        });
        assert_eq!(held["state"], "queued");
        assert_eq!(held["managedSkip"], Value::Null);
        assert!(work_exists(&sb, id), "still managed work");
    }
    as_person(&sb, &service, "task.stop", json!({"id": other}));
    wait_for(&sb, &other, "stopped", |t| t["state"] == "stopped");
    assert!(launches(&sb).is_empty());
    // The runner is the certified one again (the same file: its time is in the fingerprint),
    // and the hold ends.
    fs::rename(&certified, &claude).unwrap();
    pressure(&sb, 1);
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_all_guarded(&sb, &id, 1);
}

#[test]
fn a_persons_delegate_is_registered_when_the_stored_certificate_cannot_be_read() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
    let db = state.tasks.connection().unwrap();
    db.execute("UPDATE enforcement_certificates SET expires='x'", [])
        .unwrap();
    let id = delegate(&sb, &service, "write a note");
    assert!(work_exists(&sb, &id), "{}", task(&sb, &id));
    assert_eq!(task(&sb, &id)["managedSkip"], Value::Null);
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
        let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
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
    // `task.retry_all` takes no origin from the caller: a script's settled task is still the
    // script's when a person's session retries it.
    let settle = |id: &str| {
        AdmissionState::open(sb.pacer_home())
            .unwrap()
            .tasks
            .update_current(id, 2_000_000_000.0, |t| {
                t["state"] = json!("failed");
                Ok(())
            })
            .unwrap();
    };
    settle(&bare);
    let retry = as_person(&sb, &service, "task.retry_all", json!({"ids": [bare]}));
    let next = retry["result"]["retried"][0]["retry"]["task_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{retry}"));
    assert_ne!(next, bare);
    assert_eq!(task(&sb, next)["origin"], "external:local");
    assert!(!work_exists(&sb, next));
    resume(&sb);
}

// ---- what a person does next with their guarded task ------------------------------------

#[test]
fn a_persons_retry_restarts_the_guarded_root_in_place_and_stays_guarded() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    play(&sb, vec![Act::error("it broke")]);
    let id = delegate(&sb, &service, "write a note");
    let failed = wait_for(&sb, &id, "failed", |t| t["state"] == "failed");
    assert_all_guarded(&sb, &id, 1);
    // `task.retry`, as the app sends it.
    let params = json!({"id": id, "expect_rev": failed["rev"], "from_panel": true});
    let reply = as_person(&sb, &service, "task.retry", params);
    assert_eq!(reply["result"]["retry"]["task_id"], json!(id), "{reply}");
    assert_eq!(reply["result"]["of"]["task_id"], json!(id), "{reply}");
    wait_for(&sb, &id, "failed again", |t| {
        t["state"] == "failed" && t["attempts"].as_array().is_some_and(|a| a.len() == 2)
    });
    assert_all_guarded(&sb, &id, 2);
    // `task.retry_all`, which finishes it.
    play(&sb, vec![Act::text("done"), Act::ok("done")]);
    let reply = as_person(&sb, &service, "task.retry_all", json!({"ids": [id]}));
    assert_eq!(
        reply["result"]["retried"][0]["retry"]["task_id"],
        json!(id),
        "{reply}"
    );
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_eq!(done["origin"], "human");
    assert_eq!(done["managedSkip"], Value::Null);
    assert_all_guarded(&sb, &id, 3);
}

#[test]
fn a_persons_retry_after_the_certificate_expired_runs_plain_and_says_so() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    play(&sb, vec![Act::error("it broke")]);
    let id = delegate(&sb, &service, "write a note");
    wait_for(&sb, &id, "failed", |t| t["state"] == "failed");
    assert_all_guarded(&sb, &id, 1);
    let sql = "UPDATE enforcement_certificates SET expires=1";
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
    assert_eq!(
        state.tasks.connection().unwrap().execute(sql, []).unwrap(),
        1
    );
    play(&sb, vec![Act::text("done"), Act::ok("done")]);
    let reply = as_person(&sb, &service, "task.retry", json!({"id": id}));
    assert_eq!(reply["result"]["retry"]["task_id"], json!(id), "{reply}");
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_eq!(done["managedSkip"]["reason"], "refused");
    assert_eq!(
        done["managedSkip"]["detail"],
        "claude-code: Native subagent control verification expired"
    );
    assert!(!work_exists(&sb, &id));
    let launched = launches(&sb);
    assert_eq!(launched.len(), 2, "{launched:?}");
    assert_eq!(launched[1]["enforcement_mode"], Value::Null);
    assert_eq!(launched[1]["enforcement_token"], false);
    assert!(!launched[1]["argv"].to_string().contains("--settings"));
}

#[test]
fn a_persons_terminal_retry_stays_guarded_and_other_managed_roots_are_refused() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    play(&sb, vec![Act::error("it broke")]);
    let repo = sb.repo().to_string_lossy().into_owned();
    let id = first_word(&sb.cli_tty(&delegate_args(&repo, "write a note"), ""));
    wait_for(&sb, &id, "failed", |t| t["state"] == "failed");
    play(&sb, vec![Act::text("done"), Act::ok("done")]);
    let out = sb.cli(&["retry", &id]);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert_eq!(out.stdout.trim(), format!("{id} queued (managed retry)"));
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_all_guarded(&sb, &id, 2);
    // Another participant's managed root is restarted through `dispatch.retry` only.
    let other = submit(&sb);
    wait_for(&sb, &other, "finished", |t| t["state"] == "done");
    let reply = as_person(&sb, &service, "task.retry", json!({"id": other}));
    assert_eq!(reply["error"]["code"], "not_allowed", "{reply}");
    assert_eq!(
        reply["error"]["message"],
        "Use dispatch.retry with a requestId and revision for managed work"
    );
}

#[test]
fn a_persons_answer_continues_the_guarded_session_or_names_dispatch_answer() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    let id = delegate(&sb, &service, "write a note");
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    let session = done["harnessSession"]
        .as_str()
        .expect("a session")
        .to_owned();
    // Settled on a question, with the session or without one. Claude asks over its own live tool
    // (below), so this state, which an older record or another agent leaves, is written by hand.
    let asked = |session: Option<&str>| {
        let mut record = task(&sb, &id);
        record["state"] = json!("needs_input");
        record["question"] = json!({"text": "which file?", "at": 1.0});
        record["harnessSession"] = json!(session);
        let mut state = AdmissionState::open(sb.pacer_home()).unwrap();
        let db = state.tasks.connection().unwrap();
        let sql = "UPDATE tasks SET state='needs_input', record=?1 WHERE id=?2";
        assert_eq!(db.execute(sql, [&record.to_string(), &id]).unwrap(), 1);
        record
    };
    asked(Some(&session));
    let params = json!({"id": id, "text": "the readme"});
    let reply = as_person(&sb, &service, "task.answer", params.clone());
    assert_eq!(reply["result"]["retry"]["task_id"], json!(id), "{reply}");
    let done = wait_for(&sb, &id, "finished again", |t| {
        t["state"] == "done" && t["attempts"].as_array().is_some_and(|a| a.len() == 2)
    });
    assert_eq!(done["brief"]["qa"][0]["a"], "the readme");
    assert_all_guarded(&sb, &id, 2);
    let resumed = launches(&sb)[1]["argv"].to_string();
    assert!(
        resumed.contains("--resume") && resumed.contains(&session),
        "{resumed}"
    );
    // Without a session the refusal names `dispatch.answer`, and the app's next step works.
    let rev = asked(None)["rev"].clone();
    let reply = as_person(&sb, &service, "task.answer", params);
    assert_eq!(reply["error"]["code"], "not_allowed", "{reply}");
    assert_eq!(
        reply["error"]["message"],
        "Use dispatch.answer with a requestId and revision for managed work"
    );
    let step = json!({"id": id, "expect_rev": rev, "requestId": format!("answer-{id}-{rev}"),
        "text": "the readme"});
    let reply = as_person(&sb, &service, "dispatch.answer", step);
    assert_eq!(reply["result"]["task_id"], json!(id), "{reply}");
    wait_for(&sb, &id, "finished", |t| {
        t["state"] == "done" && t["attempts"].as_array().is_some_and(|a| a.len() == 3)
    });
    assert_all_guarded(&sb, &id, 3);
}

#[test]
fn a_persons_answer_reaches_the_guarded_agent_that_is_waiting_on_it() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    let ask = json!({"questions": [{"question": "which file?"}]});
    play(
        &sb,
        vec![
            Act::tool("AskUserQuestion", ask),
            Act::text("done"),
            Act::ok("done"),
        ],
    );
    let id = delegate(&sb, &service, "write a note");
    wait_for(&sb, &id, "asked", |t| t["question"].is_object());
    let params = json!({"id": id, "text": "the readme"});
    let reply = as_person(&sb, &service, "task.answer", params);
    assert_eq!(reply["result"]["task"]["task_id"], json!(id), "{reply}");
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    // The same attempt went on: nothing was started again.
    assert_all_guarded(&sb, &id, 1);
}

#[test]
fn a_persons_diagnostics_fix_is_judged_as_theirs_and_a_bare_bearers_is_not() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    pause(&sb);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    fs::create_dir_all(sb.pacer_home().join("diagnostics")).unwrap();
    fs::write(
        sb.pacer_home().join("diagnostics/doctor-latest.json"),
        json!({"checkedAt": now, "checks": [
            {"name": "CLI codex", "level": "fail", "detail": "codex --help exited 1"}]})
        .to_string(),
    )
    .unwrap();
    let params = json!({"check": "CLI codex", "scope": "fix"});
    let id_of = |reply: &Value| {
        reply["result"]["task"]["task_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"))
            .to_owned()
    };
    let bare = id_of(
        &sb.http(&service, "doctor.fix.delegate", params.clone())
            .json(),
    );
    assert_eq!(task(&sb, &bare)["origin"], "external:local");
    assert!(!work_exists(&sb, &bare));
    let mine = id_of(&as_person(&sb, &service, "doctor.fix.delegate", params));
    assert_eq!(task(&sb, &mine)["origin"], "human");
    // Judged as user-started work. The certificate covers one repository's control files, and the
    // fix runs in a fresh scratch repository, so it is not certified there, as in TypeScript: the
    // task says so and is never claimed as guarded.
    let skip = task(&sb, &mine)["managedSkip"].clone();
    assert_eq!(skip["reason"], "unverified", "{skip}");
    assert_eq!(task(&sb, &bare)["managedSkip"], Value::Null);
    assert!(!work_exists(&sb, &mine));
    resume(&sb);
}

#[test]
fn a_strict_launch_that_fails_before_it_starts_leaves_no_certified_event() {
    let (sb, service) = running(STRATEGY);
    certify(&sb, &service);
    // The guard failure folder cannot be made, after the certificate was read and accepted.
    let folder = sb.pacer_home().join("guard-failures");
    let _ = fs::remove_dir_all(&folder);
    fs::write(&folder, "not a folder").unwrap();
    let id = delegate(&sb, &service, "write a note");
    let failed = wait_for(&sb, &id, "failed", |t| t["state"] == "failed");
    assert!(
        failed.to_string().contains("guard failure folder"),
        "{failed}"
    );
    assert!(launches(&sb).is_empty());
    assert!(events(&sb, &id, "enforcement.checked").is_empty());
    assert!(work_exists(&sb, &id), "never run as plain work instead");
}

/// What saving the tier choices in Settings writes.
const TIER_TARGETS: &str =
    "dispatch:\n  tierTargets: {simple: medium, standard: medium, complex: frontier}\n";

/// Tier targets alone do not configure managed dispatch (`managedDispatchConfigured`): a
/// person's delegate is user-started work as without them.
#[test]
fn a_persons_delegate_with_only_tier_targets_is_user_started_work() {
    let (sb, service) = running(&format!("{STRATEGY}{TIER_TARGETS}"));
    certify(&sb, &service);
    let id = delegate(&sb, &service, "write a note");
    wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    assert_all_guarded(&sb, &id, 1);
    let node = AdmissionState::open(sb.pacer_home())
        .unwrap()
        .work(&id)
        .unwrap()
        .unwrap();
    assert_eq!(node["options"]["allowDelegation"], true);
}

/// A script's or planner's delegate is plain work and runs with nothing certified. Only a
/// strategy that really configures dispatch makes it managed, and then it waits.
#[test]
fn a_planners_delegate_with_only_tier_targets_runs_plain() {
    for (dispatch, managed) in [
        ("", false),
        ("dispatch: {}\n", false),
        (TIER_TARGETS, false),
        ("dispatch: {reservePct: 5}\n", true),
    ] {
        let (mut sb, _service) = running(&format!("{STRATEGY}{dispatch}"));
        sb.set_env("PACER_PLANNER_SESSION", "claude-code:abc123");
        let repo = sb.repo().to_string_lossy().into_owned();
        let id = first_word(&sb.cli(&delegate_args(&repo, "write a note")));
        assert_ne!(task(&sb, &id)["origin"], "human");
        if managed {
            let waiting = |t: &Value| t["queue"]["reason"] == "waiting_retry";
            wait_for(&sb, &id, "waited", waiting);
            assert!(work_exists(&sb, &id) && launches(&sb).is_empty());
        } else {
            wait_for(&sb, &id, "finished", |t| t["state"] == "done");
            assert!(!work_exists(&sb, &id), "{dispatch}");
            assert_eq!(launches(&sb)[0]["enforcement_mode"], Value::Null);
        }
        assert_eq!(task(&sb, &id)["managedSkip"], Value::Null, "{dispatch}");
    }
}

/// M3 A6c1: a certificate covers headless launches. The same managed delegate that launches
/// guarded without a terminal waits when it asks for one, and nothing ever starts for it.
#[test]
fn a_certified_runner_never_opens_a_terminal_for_strict_work() {
    let (sb, service) = running(&format!("{STRATEGY}dispatch: {{reservePct: 5}}\n"));
    certify(&sb, &service);
    let ask = |goal: &str, interactive: bool| {
        let params = json!({"goal": goal, "repo": sb.repo(), "interactive": interactive});
        let reply = sb.http(&service, "task.delegate", params).json();
        reply["result"]["task_id"].as_str().unwrap().to_owned()
    };
    let headless = ask("write a note", false);
    wait_for(&sb, &headless, "finished", |t| t["state"] == "done");
    assert_all_guarded(&sb, &headless, 1);
    let terminal = ask("sit with me", true);
    let waits = wait_for(&sb, &terminal, "was held", |t| {
        t["queue"]["nextAt"].is_number()
    });
    let detail = waits["queue"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("Native child blocking for conversation launches has not been verified"),
        "{detail}"
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(launches(&sb).len(), 1);
    assert!(!sb.pacer_home().join("runs").join(&terminal).exists());
    assert!(work_exists(&sb, &terminal));
    // A person's own is not strict work (`userStartedWork`): it is a plain conversation.
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    let params = json!({"goal": "mine", "repo": sb.repo(), "interactive": true});
    let reply = as_person(&sb, &service, "task.delegate", params);
    let mine = reply["result"]["task_id"].as_str().unwrap();
    assert!(!work_exists(&sb, mine));
}
