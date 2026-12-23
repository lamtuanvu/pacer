#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! M3 A1: a task whose runner uses an endpoint account launches with the core off. The
//! `opencode` here is a shell stub in front of the ACP stub. At each launch it records that it
//! got `OPENCODE_CONFIG` (and the file it names) and the key, and audits, from the inside, that
//! the key is in no ancestor's argv or environment and in no file under `PACER_HOME` except
//! `secrets/ep.key`. The key reaches it only as the wrapper's fd-3 frame put it in the agent's
//! environment (`opencode.json` names it as `{env:PACER_KEY_EP}`); the wrapper's own environment
//! and `launch.json` never hold it, so the frame is the only possible source.
use pacer_acceptance::stubs::acp::Scenario;
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

const KEY: &str = "sk-endpoint-0123456789SECRET";
const WAIT: Duration = Duration::from_secs(90);
const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\n  \"opencode#ep\": {model: pacer-ep/m1}\nrouting:\n  - default: [\"opencode#ep\"]\n";

fn write_key(home: &Path) {
    fs::create_dir_all(home.join("secrets")).unwrap();
    fs::set_permissions(home.join("secrets"), fs::Permissions::from_mode(0o700)).unwrap();
    let key = home.join("secrets/ep.key");
    fs::write(&key, KEY).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
}

/// The stub `opencode`. `fail_first` makes the first attempt's prompt fail (the runner stays
/// healthy, so a retry routes to it again).
fn opencode(sb: &Sandbox, fail_first: bool) -> std::path::PathBuf {
    let proof = sb.scratch("proof").join("launches");
    fs::write(&proof, "").unwrap();
    let acp = sb.scratch("acp-bin").join("opencode");
    let _ = fs::remove_file(&acp);
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pacer-stub-acp"), &acp).unwrap();
    let scenario = sb.scratch("acp-scenario").join("s.json");
    fs::write(&scenario, Scenario::ok("all done").to_json().to_string()).unwrap();
    let failing = sb.scratch("acp-scenario").join("fail.json");
    let broken = Scenario {
        turns: vec![vec![pacer_acceptance::stubs::acp::Act::Fail("boom".into())]],
        ..Scenario::default()
    };
    fs::write(&failing, broken.to_json().to_string()).unwrap();
    let home = sb.pacer_home();
    sb.stub_script(
        "opencode",
        &format!(
            r#"#!/bin/sh
KEY='{KEY}'
PROOF='{proof}'
HOME_DIR='{home}'
audit() {{
  p=$$
  leaks=""
  [ -z "$PACER_KEY_OTHER" ] || leaks="$leaks other-account"
  while [ "$p" -gt 1 ]; do
    tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | grep -qF "$KEY" && leaks="$leaks argv:$p"
    if [ "$p" != "$$" ]; then grep -aqF "$KEY" /proc/$p/environ 2>/dev/null && leaks="$leaks env:$p"; fi
    p=$(sed 's/.*) //' /proc/$p/stat 2>/dev/null | awk '{{print $2}}')
    [ -n "$p" ] || break
  done
  files=$(grep -rlaF "$KEY" "$HOME_DIR" 2>/dev/null | grep -v '/secrets/ep.key$' | tr '\n' ' ')
  [ -z "$files" ] || leaks="$leaks files:$files"
  echo "$leaks"
}}
case "$1" in
  acp)
    # Only an attempt (`PACER_ROLE=executor`) is a launch; a handshake probe is not.
    [ "$PACER_ROLE" = executor ] || exec '{acp}' "$@"
    n=$(wc -l < "$PROOF")
    cfg=no; [ -f "$OPENCODE_CONFIG" ] && grep -q '{{env:PACER_KEY_EP}}' "$OPENCODE_CONFIG" && cfg=ok
    key=no; [ "$PACER_KEY_EP" = "$KEY" ] && key=ok
    content=no; case "$OPENCODE_CONFIG_CONTENT" in *pacer-ep/m1*) content=ok ;; esac
    echo "launch cfg=$cfg key=$key content=$content leaks=[$(audit)]" >> "$PROOF"
    scen='{scenario}'
    {fail}
    PACER_STUB_ACP_SCENARIO="$scen" exec '{acp}' "$@" ;;
  run)
    cfg=no; [ -f "$OPENCODE_CONFIG" ] && cfg=ok
    key=no; [ "$PACER_KEY_EP" = "$KEY" ] && key=ok
    echo "run cfg=$cfg key=$key other=[$PACER_KEY_OTHER] argv=[$(tr '\0' ' ' < /proc/$$/cmdline | grep -cF "$KEY")]" >> "$PROOF"
    printf ok > hello.txt ;;
  *) exec '{acp}' "$@" ;;
esac
"#,
            proof = proof.display(),
            home = home.display(),
            scenario = scenario.display(),
            acp = acp.display(),
            fail = if fail_first {
                format!("[ \"$n\" -gt 0 ] || scen='{}'", failing.display())
            } else {
                String::new()
            },
        ),
    );
    proof
}

fn setup(fail_first: bool) -> (Sandbox, std::path::PathBuf) {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_LOGIN_ENV", "off");
    // Keys the service holds for other accounts, and an old one of this account.
    sb.set_env("PACER_KEY_OTHER", "sk-another-accounts-key-000");
    sb.set_env("PACER_KEY_EP", "sk-an-old-key-of-this-account");
    let home = sb.pacer_home();
    fs::create_dir_all(&home).unwrap();
    // Select the attempt runner; the default under test-seams only records launches.
    fs::write(home.join(".test-launch-real"), "").unwrap();
    fs::write(home.join("strategy.yaml"), STRATEGY).unwrap();
    write_key(&home);
    let proof = opencode(&sb, fail_first);
    (sb, proof)
}

fn call(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn delegate(sb: &Sandbox, service: &Service, op: &str) -> String {
    let params = if op == "task.delegate" {
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true})
    } else {
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(), "options": {}})
    };
    if op == "task.delegate" {
        return call(sb, service, op, params)["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
    }
    // New managed work is strict, and an OpenCode endpoint cannot be certified without a
    // host-observed canary, so a strict root would (rightly) wait. This scenario is about the
    // key's delivery, so the node is rewritten to cooperative, as older work nodes are, while
    // the drain is paused.
    call(sb, service, "delegation.pause", json!({"for": "1h"}));
    let id = call(sb, service, op, params)["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pacer_lifecycle::AdmissionState::open(sb.pacer_home())
        .unwrap()
        .tasks
        .connection()
        .unwrap()
        .execute(
            "UPDATE work_nodes SET options=json_set(options,'$.delegationEnforcement','cooperative') WHERE task_id=?",
            [&id],
        )
        .unwrap();
    call(sb, service, "delegation.resume", json!({}));
    id
}

fn settled(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let get = || call(sb, service, "task.get", json!({"id": id}));
    let done = |t: &Value| {
        matches!(
            t["state"].as_str(),
            Some("done" | "partial" | "failed" | "limit" | "stopped")
        )
    };
    assert!(
        sb.wait_until(WAIT, || done(&get())),
        "never settled: {}",
        get()
    );
    get()
}

fn launches(proof: &Path) -> Vec<String> {
    fs::read_to_string(proof)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn every_launch_is_clean(lines: &[String]) {
    for line in lines {
        assert_eq!(
            line, "launch cfg=ok key=ok content=ok leaks=[]",
            "launch record: {line}"
        );
    }
}

/// The key bytes sit in `secrets/ep.key` and in no other file under the home, once the run has
/// settled (the stub audited the live run directory while the agent ran).
fn home_holds_the_key_once(sb: &Sandbox) {
    let home = sb.pacer_home();
    let mut stack = vec![home.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path != home.join("secrets/ep.key") {
                let bytes = fs::read(&path).unwrap_or_default();
                assert!(
                    !String::from_utf8_lossy(&bytes).contains(KEY),
                    "key leaked into {}",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn a_delegated_task_on_an_endpoint_runner_launches_with_the_key_on_fd_3_only() {
    let (sb, proof) = setup(false);
    let service = sb.serve();
    let id = delegate(&sb, &service, "task.delegate");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["attempts"][0]["exitCode"], 0, "{t}");
    let lines = launches(&proof);
    assert_eq!(lines.len(), 1, "{lines:?}");
    every_launch_is_clean(&lines);
    // The refusal this replaces is gone from the record.
    assert!(
        !t.to_string().contains("not available in this build"),
        "{t}"
    );
    let config: Value =
        serde_json::from_slice(&fs::read(sb.pacer_home().join("opencode/opencode.json")).unwrap())
            .unwrap();
    assert_eq!(
        config["provider"]["pacer-ep"]["options"]["apiKey"],
        "{env:PACER_KEY_EP}"
    );
    home_holds_the_key_once(&sb);
    drop(service);
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn dispatch_submit_on_an_endpoint_runner_launches_the_same_way() {
    let (sb, proof) = setup(false);
    let service = sb.serve();
    let id = delegate(&sb, &service, "dispatch.submit");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    let lines = launches(&proof);
    assert_eq!(lines.len(), 1, "{lines:?}");
    every_launch_is_clean(&lines);
    home_holds_the_key_once(&sb);
}

#[test]
fn a_retry_delivers_the_key_again_on_a_fresh_fd_3() {
    let (sb, proof) = setup(true);
    let service = sb.serve();
    let id = delegate(&sb, &service, "task.delegate");
    let first = settled(&sb, &service, &id);
    assert_eq!(first["state"], "failed", "{first}");
    assert_eq!(launches(&proof).len(), 1, "the first launch ran once");
    let retried = call(&sb, &service, "task.retry", json!({"id": id}));
    let again = retried["retry"]["task_id"]
        .as_str()
        .or(retried["retry"]["id"].as_str())
        .unwrap_or_else(|| panic!("{retried}"))
        .to_owned();
    let second = settled(&sb, &service, &again);
    assert_eq!(second["state"], "done", "{second}");
    let lines = launches(&proof);
    assert_eq!(lines.len(), 2, "{lines:?}");
    every_launch_is_clean(&lines);
    home_holds_the_key_once(&sb);
}

/// The acceptance command runs what the agent wrote, so it gets no account's key, nor pacer's.
#[test]
fn an_acceptance_command_gets_no_endpoint_key() {
    let (mut sb, proof) = setup(false);
    sb.set_env("PACER_AUTH_TOKEN", "service-bearer-secret");
    let service = sb.serve();
    let seen = sb.scratch("proof").join("acceptance");
    let id = call(
        &sb,
        &service,
        "task.delegate",
        json!({"goal": "write a note", "repo": sb.repo().display().to_string(), "difficulty": "simple",
            "force": true, "acceptance": format!("env > '{}'", seen.display())}),
    )["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    every_launch_is_clean(&launches(&proof));
    let env = fs::read_to_string(&seen).unwrap();
    assert!(env.contains("PATH="), "{env}");
    for name in ["PACER_KEY_", "PACER_AUTH_TOKEN"] {
        assert!(!env.contains(name), "the acceptance command got {name}");
    }
}

/// A task that moves from one endpoint account to another carries only the second one's key.
#[test]
fn a_fallback_to_another_endpoint_gets_that_accounts_key_only() {
    let (sb, _) = setup(false);
    let home = sb.pacer_home();
    fs::write(
        home.join("strategy.yaml"),
        STRATEGY
            .replace("runners:\n", "  two:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  \"opencode#two\": {model: pacer-two/m1}\n")
            .replace("[\"opencode#ep\"]", "[\"opencode#ep\", \"opencode#two\"]"),
    )
    .unwrap();
    let key = home.join("secrets/two.key");
    fs::write(&key, "sk-the-second-key").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let seen = sb.scratch("proof").join("keys");
    let acp = sb.scratch("acp-bin").join("opencode");
    let scenario = sb.scratch("acp-scenario").join("s.json");
    sb.stub_script(
        "opencode",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = acp ] && [ \"$PACER_ROLE\" = executor ]; then\n  env | grep '^PACER_KEY_' | sort | tr '\\n' ' ' >> '{}'\n  echo >> '{}'\n  [ $(wc -l < '{}') -gt 1 ] || exit 1\n  export PACER_STUB_ACP_SCENARIO='{}'\nfi\nexec '{}' \"$@\"\n",
            seen.display(), seen.display(), seen.display(), scenario.display(), acp.display(),
        ),
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "task.delegate");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    let keys = fs::read_to_string(&seen).unwrap();
    let mut keys: Vec<&str> = keys.lines().map(str::trim).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            &format!("PACER_KEY_EP={KEY}"),
            "PACER_KEY_TWO=sk-the-second-key"
        ]
    );
}

#[test]
fn a_missing_key_never_starts_an_agent() {
    // Routing already holds a runner whose key is gone, so the task stays queued with no
    // attempt; the prepare-time refusal text is the unit test in `prepare`.
    let (sb, proof) = setup(false);
    fs::remove_file(sb.pacer_home().join("secrets/ep.key")).unwrap();
    let service = sb.serve();
    let id = delegate(&sb, &service, "task.delegate");
    let get = || call(&sb, &service, "task.get", json!({"id": id}));
    // The routing view is the stable condition: the runner is listed with its state.
    assert!(
        sb.wait_until(Duration::from_secs(30), || get()["retryOptions"][0]["id"]
            == "opencode#ep"),
        "{}",
        get()
    );
    let t = get();
    assert_eq!(t["state"], "queued", "{t}");
    assert_eq!(t["attempts"].as_array().map(Vec::len), Some(0), "{t}");
    assert!(
        launches(&proof).is_empty(),
        "an agent started without its key"
    );
}

const OPENCODE_SOURCE: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  oc: {kind: endpoint, source: opencode, provider: ext, usage: unmetered}\nrunners:\n  claude-code: {}\n  \"opencode#oc\": {model: ext/m1}\nrouting:\n  - default: [\"opencode#oc\"]\n";

#[test]
fn a_source_opencode_account_launches_with_the_plain_opencode_env() {
    let (sb, proof) = setup(false);
    fs::write(sb.pacer_home().join("strategy.yaml"), OPENCODE_SOURCE).unwrap();
    let service = sb.serve();
    let id = delegate(&sb, &service, "task.delegate");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    // An agent ran with no managed config and no key (the stub reports both as absent).
    let lines = launches(&proof);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("launch cfg=no key=no "), "{lines:?}");
}

/// A regression check on fd-3/env delivery for the `run` path. `account.test` itself is
/// pre-existing native code (endpoint_net owns its scenarios); A1 did not change it.
#[test]
fn account_test_runs_the_test_task_with_the_config_and_the_key() {
    let (sb, proof) = setup(false);
    let service = sb.serve();
    let state = call(&sb, &service, "account.test", json!({"name": "ep"}));
    assert_eq!(state["state"], "ready", "{state}");
    let lines = launches(&proof);
    assert_eq!(
        lines,
        vec!["run cfg=ok key=ok other=[] argv=[0]".to_owned()],
        "{lines:?}"
    );
    home_holds_the_key_once(&sb);
}
