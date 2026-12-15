#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.15 step 6, W8: a delegated task's log is the text rendering of its `protocol.jsonl`, over
//! `task.log` on both doors and over the follow stream, which ends with `event: done`. One run per
//! driver (claude, codex app-server, ACP through grok), played by the protocol stubs; and a home
//! written by the TypeScript release, whose `stdout` file is still served as it is (F1).
use pacer_acceptance::stubs::{acp, claude, codex};
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const WAIT: Duration = Duration::from_secs(90);

fn strategy(runner: &str) -> String {
    let planner = if runner == "claude-code" {
        "codex"
    } else {
        "claude-code"
    };
    format!(
        "planner: {planner}\naccounts:\n  claude: {{kind: claude, usage: unmetered, usage_source: unmetered}}\n  codex: {{kind: codex, usage: unmetered, usage_source: unmetered}}\n  grok: {{kind: grok, usage: unmetered, usage_source: unmetered}}\nrunners:\n  {runner}: {{}}\nrouting:\n  - default: [{runner}]\n"
    )
}

fn setup(runner: &str) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy(runner)).unwrap();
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
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    sb
}

/// Puts `name` on the sandbox PATH: the protocol stub when argv matches `serve`, else a probe.
fn agent(sb: &Sandbox, name: &str, serve: &str, env: (&str, &PathBuf), stub: &str) {
    sb.stub(&format!("{name}-probe"), Recipe::Ok);
    sb.stub_script(
        name,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  {serve}) {}='{}' exec '{stub}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/{name}-probe\" \"$@\" ;;\nesac\n",
            env.0,
            env.1.display()
        ),
    );
}

fn scenario(sb: &Sandbox, name: &str, json: &Value) -> PathBuf {
    let file = sb
        .scratch(&format!("{name}-scenario"))
        .join("scenario.json");
    fs::write(&file, json.to_string()).unwrap();
    file
}

struct Driver {
    runner: &'static str,
    driver: &'static str,
    /// What the rendered log must contain.
    lines: &'static [&'static str],
}

const DRIVERS: [Driver; 3] = [
    Driver {
        runner: "claude-code",
        driver: "claude",
        lines: &["all done\n"],
    },
    Driver {
        runner: "codex",
        driver: "codex-app-server",
        lines: &["[tool] shell echo hi\n", "all done\n"],
    },
    Driver {
        runner: "grok",
        driver: "acp",
        lines: &["all done"],
    },
];

fn install(sb: &Sandbox, driver: &Driver) {
    match driver.driver {
        "claude" => {
            let s = claude::Scenario {
                turns: vec![vec![
                    claude::Act::text("all done"),
                    claude::Act::ok("all done"),
                ]],
                ..claude::Scenario::default()
            };
            let file = scenario(sb, "claude", &s.to_json());
            agent(
                sb,
                "claude",
                "*stream-json*",
                ("PACER_STUB_CLAUDE_SCENARIO", &file),
                env!("CARGO_BIN_EXE_pacer-stub-claude"),
            );
        }
        "codex-app-server" => {
            let s = codex::Scenario {
                turns: vec![vec![
                    codex::Act::Command("echo hi".into()),
                    codex::Act::text("all done"),
                ]],
                ..codex::Scenario::default()
            };
            let file = scenario(sb, "codex", &s.to_json());
            agent(
                sb,
                "codex",
                "*app-server*",
                ("PACER_STUB_CODEX_SCENARIO", &file),
                env!("CARGO_BIN_EXE_pacer-stub-codex"),
            );
        }
        _ => {
            let file = scenario(sb, "acp", &acp::Scenario::ok("all done").to_json());
            sb.stub_script(
                "grok-whoami",
                "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'grok 1.0.0' ;;\n  --help) printf 'Commands:\\n  whoami   Show the account\\n' ;;\n  whoami) echo '{\"isAuthenticated\":true,\"status\":\"authenticated\"}' ;;\nesac\nexit 0\n",
            );
            // The stub names the agent it plays by its own file name.
            let named = sb.scratch("acp-bin").join("grok");
            std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pacer-stub-acp"), &named).unwrap();
            sb.stub_script(
                "grok",
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n  *agent*stdio*) PACER_STUB_ACP_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/grok-whoami\" \"$@\" ;;\nesac\n",
                    file.display(),
                    named.display()
                ),
            );
        }
    }
}

fn delegate(sb: &Sandbox, service: &Service) -> String {
    let params = json!({"goal": "write a note", "repo": sb.repo().display().to_string(),
        "difficulty": "simple", "force": true});
    let reply = sb.http(service, "task.delegate", params);
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn state(sb: &Sandbox, service: &Service, id: &str) -> Value {
    sb.http(service, "task.get", json!({"id": id})).json()["result"].clone()
}

fn settled(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let done = |t: &Value| matches!(t["state"].as_str(), Some("done" | "failed" | "stopped"));
    assert!(
        sb.wait_until(WAIT, || done(&state(sb, service, id))),
        "{}\n{}",
        state(sb, service, id),
        sb.stderr_lines().join("\n")
    );
    state(sb, service, id)
}

/// Every `log` frame of the follow stream, concatenated, and whether `event: done` ended it.
fn follow(sb: &Sandbox, service: &Service, id: &str) -> (String, String, bool) {
    let mut stream = sb.sse(service, &format!("/v3/tasks/{id}/log?follow=1"));
    assert_eq!(stream.content_type(), Some("text/event-stream"));
    let (mut stdout, mut stderr) = (String::new(), String::new());
    while let Some(event) = stream.next_event(Duration::from_secs(20)) {
        match event.event.as_str() {
            "log" => {
                let data: Value = serde_json::from_str(&event.data).unwrap();
                stdout.push_str(data["stdout"].as_str().unwrap());
                stderr.push_str(data["stderr"].as_str().unwrap());
            }
            "done" => return (stdout, stderr, true),
            other => panic!("unexpected event {other}"),
        }
    }
    (stdout, stderr, false)
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn a_native_run_logs_rendered_text_over_both_doors_and_the_follow_stream() {
    for driver in &DRIVERS {
        let sb = setup(driver.runner);
        install(&sb, driver);
        let service = sb.serve();
        let id = delegate(&sb, &service);
        let task = settled(&sb, &service, &id);
        let run = sb.pacer_home().join("runs").join(&id).join("1");
        assert_eq!(
            task["state"],
            "done",
            "{}: {task}\n{}\n{}",
            driver.driver,
            fs::read_to_string(run.join("stderr")).unwrap_or_default(),
            fs::read_to_string(run.join("protocol.jsonl")).unwrap_or_default()
        );
        let journal = fs::metadata(run.join("protocol.jsonl")).unwrap().len();
        assert!(
            !run.join("stdout").exists(),
            "{}: native runs have no stdout file",
            driver.driver
        );

        let http = sb.http(&service, "task.log", json!({"id": id})).json()["result"].clone();
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        let stdio = rpc.call("task.log", json!({"id": id}))["result"].clone();
        assert_eq!(rpc.finish(), Some(0));
        assert_eq!(http, stdio, "{}: the doors differ", driver.driver);
        let text = http["stdout"].as_str().unwrap();
        for line in driver.lines {
            assert!(
                text.contains(line),
                "{}: {line:?} not in {http}; task {}",
                driver.driver,
                sb.http(&service, "task.get", json!({"id": id})).body
            );
        }
        assert!(
            !text.contains("\"jsonrpc\"") && !text.contains("\"type\""),
            "{text:?}"
        );
        assert_eq!(http["done"], true, "{http}");
        assert_eq!(
            http["next"]["stdout"], journal,
            "offsets count journal bytes: {http}"
        );
        let tail = sb
            .http(&service, "task.log", json!({"id": id, "stdout": journal}))
            .json()["result"]
            .clone();
        assert_eq!(
            (tail["stdout"].as_str(), tail["next"]["stdout"].as_u64()),
            (Some(""), Some(journal))
        );

        let (streamed, _, done) = follow(&sb, &service, &id);
        assert!(
            done,
            "{}: the stream never ended with event: done",
            driver.driver
        );
        assert_eq!(
            streamed, text,
            "{}: the stream differs from task.log",
            driver.driver
        );
        quiet(&sb);
    }
}

#[test]
fn a_home_written_by_the_typescript_release_keeps_its_stdout() {
    let sb = Sandbox::new(Opts::core_off());
    let home = sb.pacer_home();
    let id = "t-20261029-100000-0001";
    let run = home.join("runs").join(id);
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("stdout"), "legacy line one\nlegacy line two\n").unwrap();
    fs::write(run.join("stderr"), "warn\n").unwrap();
    let created = 1_700_000_000.0;
    let task = json!({"id": id, "rev": 3, "state": "done", "createdAt": created, "settledAt": created + 60.0,
        "brief": {"repo": sb.repo(), "goal": "old"}, "executor": "codex",
        "attempts": [{"startedAt": created, "endedAt": created + 60.0}], "run": {"dir": run}});
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::write(
        home.join("tasks").join(format!("{id}.json")),
        task.to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let log = sb.http(&service, "task.log", json!({"id": id})).json()["result"].clone();
    assert_eq!(log["stdout"], "legacy line one\nlegacy line two\n", "{log}");
    assert_eq!(log["next"]["stdout"], 32, "{log}");
    assert_eq!(log["done"], true);
    let (stdout, stderr, done) = follow(&sb, &service, id);
    assert_eq!(
        (stdout.as_str(), stderr.as_str(), done),
        ("legacy line one\nlegacy line two\n", "warn\n", true)
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn a_long_native_log_follows_across_page_boundaries_and_ends_with_done() {
    let sb = setup("claude-code");
    let line = |n: usize| format!("line {n:05} {}", "w".repeat(200));
    let mut acts: Vec<claude::Act> = (0..2_000).map(|n| claude::Act::text(&line(n))).collect();
    acts.push(claude::Act::ok("all done"));
    let s = claude::Scenario {
        turns: vec![acts],
        ..claude::Scenario::default()
    };
    let file = scenario(&sb, "claude", &s.to_json());
    agent(
        &sb,
        "claude",
        "*stream-json*",
        ("PACER_STUB_CLAUDE_SCENARIO", &file),
        env!("CARGO_BIN_EXE_pacer-stub-claude"),
    );
    let service = sb.serve();
    let id = delegate(&sb, &service);
    assert_eq!(settled(&sb, &service, &id)["state"], "done");
    let journal = fs::metadata(
        sb.pacer_home()
            .join("runs")
            .join(&id)
            .join("1/protocol.jsonl"),
    )
    .unwrap()
    .len();
    assert!(journal > 2 * 256 * 1024, "{journal}");
    let expected: String = (0..2_000).map(|n| format!("{}\n", line(n))).collect();
    let (streamed, _, done) = follow(&sb, &service, &id);
    assert!(done, "no event: done");
    assert_eq!(streamed, expected);
    let (mut offset, mut paged) = (0, String::new());
    loop {
        let page = sb
            .http(&service, "task.log", json!({"id": id, "stdout": offset}))
            .json()["result"]
            .clone();
        paged.push_str(page["stdout"].as_str().unwrap());
        let next = page["next"]["stdout"].as_u64().unwrap();
        if next == offset {
            break;
        }
        offset = next;
    }
    assert_eq!((paged, offset), (expected, journal));
}
