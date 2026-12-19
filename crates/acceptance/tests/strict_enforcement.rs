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

/// A strict managed root whose origin is `origin`, created while the drain is paused.
///
/// The `origin` is written into the task record by hand: no native operation produces a
/// user-started strict root yet, because native admission does not port `userStartedWork`
/// (review P2-1, piece A3d). This proves the `unmanageUnreachableRoot` mechanics only.
fn submit_as(sb: &Sandbox, origin: &str) -> String {
    submit_as_goal(sb, origin, "write a note")
}

fn submit_as_goal(sb: &Sandbox, origin: &str, goal: &str) -> String {
    let home = sb.pacer_home();
    fs::create_dir_all(home.join("state")).unwrap();
    let pause = home.join("state/pause.json");
    fs::write(
        &pause,
        json!({"until": 4_000_000_000.0, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
    let id = submit_goal(sb, goal);
    AdmissionState::open(&home)
        .unwrap()
        .tasks
        .update_current(&id, 2_000_000_000.0, |t| {
            t["origin"] = json!(origin);
            Ok(())
        })
        .unwrap();
    fs::remove_file(pause).unwrap();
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
fn an_uncertified_runner_leaves_a_human_root_to_run_unmanaged() {
    let (sb, _service) = running(STRATEGY);
    let id = submit_as(&sb, "human");
    let done = wait_for(&sb, &id, "finished", |t| t["state"] == "done");
    // No strict route existed and the root had no child: it ran as plain work, and says why.
    assert_eq!(done["managedSkip"]["reason"], "refused");
    let detail = done["managedSkip"]["detail"].as_str().unwrap();
    assert!(detail.starts_with("claude-code: "), "{detail}");
    assert!(detail.contains(UNVERIFIED), "{detail}");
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
    let id = submit_as(&sb, "agent");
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
    let id = submit_as(&sb, "agent");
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
    let second = submit_as_goal(&sb, "agent", "write a second note");
    let waiting = wait_for(&sb, &second, "waited", |t| {
        t["queue"]["reason"] == "waiting_retry"
    });
    assert_eq!(
        waiting["queue"]["detail"],
        "claude-code: Executor or native control configuration changed"
    );
    // A certificate that expired.
    forge("UPDATE enforcement_certificates SET expires=1");
    let third = submit_as_goal(&sb, "agent", "write a third note");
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
    let id = submit_as(&sb, "agent");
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
    let id = submit_as(&sb, "agent");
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
