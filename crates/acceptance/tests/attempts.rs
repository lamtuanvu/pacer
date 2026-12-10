#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.9b scenarios: the attempt runner over the real drivers, with the core off. A delegated
//! task is drained, launched through the gated wrapper (`pacer _attempt`) and settled from the
//! protocol the stub agents speak. Stub agents are first on `PATH`; `launchctl` and `systemctl`
//! are recording stubs; `HOME` and `PACER_HOME` are temporary. Exits are driven by end-of-file
//! on the agent's input (the close frame), never by `exit_after_turns`.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn setup(strategy: &str) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_LOGIN_ENV", "off");
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let log = sb.scratch("service-manager-calls").join("calls.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!("#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n", log.display()),
        );
    }
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    sb
}

fn claude(sb: &Sandbox, scenario: &Scenario) {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    // Status probes (`--version`, sign-in checks) get the plain recipe stub; the protocol
    // session (`--output-format stream-json`) gets the scenario stub.
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
}

fn delegate(sb: &Sandbox, service: &Service, goal: &str) -> String {
    let reply = sb.http(
        service,
        "task.delegate",
        json!({"goal": goal, "repo": sb.repo().display().to_string(),
            "difficulty": "simple", "force": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"].as_str().unwrap().to_owned()
}

fn task(sb: &Sandbox, service: &Service, id: &str) -> Value {
    sb.http(service, "task.get", json!({"id": id})).json()["result"].clone()
}

fn settled(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let done = |t: &Value| {
        matches!(t["state"].as_str(), Some("done" | "partial" | "failed" | "limit" | "stopped"))
    };
    assert!(
        sb.wait_until(WAIT, || done(&task(sb, service, id))),
        "never settled: {}",
        task(sb, service, id)
    );
    task(sb, service, id)
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn d1_a_claude_task_runs_to_done_and_exits_on_the_close_frame() {
    let sb = setup(CLAUDE);
    claude(&sb, &Scenario { turns: vec![vec![Act::text("all done"), Act::ok("all done")]], ..Scenario::default() });
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["attempts"].as_array().unwrap().len(), 1, "{t}");
    assert_eq!(t["attempts"][0]["exitCode"], 0, "{t}");
    assert!(t["summary"].as_str().unwrap().contains("all done"), "{t}");
    assert!(t["run"].is_null(), "{t}");
    drop(service);
    quiet(&sb);
}
