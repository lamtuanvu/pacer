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
    setup_with(strategy, &[])
}

fn setup_with(strategy: &str, env: &[(&str, &str)]) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    for (k, v) in env {
        sb.set_env(k, v);
    }
    fs::create_dir_all(sb.pacer_home()).unwrap();
    // Select the attempt runner; the default under test-seams only records launches.
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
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
    reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn task(sb: &Sandbox, service: &Service, id: &str) -> Value {
    sb.http(service, "task.get", json!({"id": id})).json()["result"].clone()
}

fn settled(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let done = |t: &Value| {
        matches!(
            t["state"].as_str(),
            Some("done" | "partial" | "failed" | "limit" | "stopped")
        )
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
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
            ..Scenario::default()
        },
    );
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

#[test]
fn a_task_is_refused_as_the_plugin_call_is_while_pacer_exec_direct_is_off() {
    // Every local attempt is owned by the bundled `pacer-exec-direct` plugin (`runOwnedDirect*`).
    let sb = setup(&format!(
        "{CLAUDE}plugins:\n  disabled: [pacer-exec-direct]\n"
    ));
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_ne!(t["state"], "done", "{t}");
    assert!(
        t.to_string()
            .contains("plugin pacer-exec-direct is disabled"),
        "{t}"
    );
    drop(service);
    quiet(&sb);
}

const BOTH: &str = "planner: cursor\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  cursor: {kind: cursor, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [claude-code, codex]\n";

fn codex(sb: &Sandbox, scenario: &pacer_acceptance::stubs::codex::Scenario) {
    let file = sb.scratch("codex-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    sb.stub("codex-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "codex",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  app-server) PACER_STUB_CODEX_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/codex-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-codex")
        ),
    );
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
}

#[test]
fn d1_a_codex_task_runs_to_done_with_a_usage_row() {
    let sb = setup(
        &CLAUDE
            .replace("planner: codex", "planner: claude-code")
            .replace("claude-code: {}", "codex: {}")
            .replace("[claude-code]", "[codex]"),
    );
    codex(&sb, &pacer_acceptance::stubs::codex::Scenario::default());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert_eq!(t["executor"], "codex", "{t}");
    assert_eq!(
        t["attempts"][0]["tokens"]["extractor"], "codex-app-server@1",
        "{t}"
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn e1_a_limit_falls_back_to_the_next_executor_once() {
    let sb = setup(BOTH);
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![
                Act::Retry {
                    error: "rate_limit".into(),
                    delay_ms: 10,
                },
                Act::error("usage limit reached, resets in 2h"),
            ]],
            exit_code: 1,
            ..Scenario::default()
        },
    );
    codex(&sb, &pacer_acceptance::stubs::codex::Scenario::default());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    let attempts = t["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{t}");
    assert_eq!(attempts[0]["executor"], "claude-code", "{t}");
    assert_eq!(attempts[0]["limitHit"], true, "{t}");
    assert_eq!(attempts[1]["executor"], "codex", "{t}");
    drop(service);
    quiet(&sb);
}

#[test]
fn e10_when_every_executor_hit_a_limit_the_task_settles_limit() {
    let sb = setup(CLAUDE);
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![
                Act::Retry {
                    error: "rate_limit".into(),
                    delay_ms: 10,
                },
                Act::error("usage limit reached, resets in 2h"),
            ]],
            exit_code: 1,
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "limit", "{t}");
    assert_eq!(t["attempts"].as_array().unwrap().len(), 1, "{t}");
    assert!(
        t["summary"].as_str().unwrap().contains("hit a limit"),
        "{t}"
    );
    drop(service);
    quiet(&sb);
}

fn codex_only() -> String {
    CLAUDE
        .replace("planner: codex", "planner: claude-code")
        .replace("claude-code: {}", "codex: {}")
        .replace("[claude-code]", "[codex]")
}

#[test]
fn a_final_text_that_asks_stores_needs_input_and_frees_the_lease() {
    let sb = setup(&codex_only());
    codex(
        &sb,
        &pacer_acceptance::stubs::codex::Scenario {
            turns: vec![vec![pacer_acceptance::stubs::codex::Act::text(
                "Should I also update the docs?",
            )]],
            ..Default::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    assert!(
        sb.wait_until(WAIT, || task(&sb, &service, &id)["state"] == "needs_input"),
        "{}",
        task(&sb, &service, &id)
    );
    let t = task(&sb, &service, &id);
    assert!(
        t["question"]["text"]
            .as_str()
            .is_some_and(|q| q.contains("update the docs")),
        "{t}"
    );
    assert!(sb.wait_until(
        WAIT,
        || pacer_admission::lease_count(&sb.pacer_home()).unwrap() == 0
    ));
    drop(service);
    quiet(&sb);
}

#[test]
fn e7_edits_with_a_failed_turn_settle_partial() {
    use pacer_acceptance::stubs::codex::{Act as C, Scenario as S};
    let sb = setup(&codex_only());
    codex(
        &sb,
        &S {
            turns: vec![vec![
                C::WriteFile {
                    path: "out.txt".into(),
                    text: "half\n".into(),
                },
                C::Complete {
                    status: "failed".into(),
                    error: json!({"message": "boom"}),
                },
            ]],
            ..Default::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "partial", "{t}");
    drop(service);
    quiet(&sb);
}

#[test]
fn the_work_lease_is_held_while_the_agent_runs_and_released_at_settle() {
    let sb = setup(CLAUDE);
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::Sleep(3000), Act::text("late"), Act::ok("late")]],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    assert!(
        sb.wait_until(WAIT, || pacer_admission::lease_count(&sb.pacer_home())
            .unwrap()
            == 1),
        "no lease while running"
    );
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    assert!(sb.wait_until(
        WAIT,
        || pacer_admission::lease_count(&sb.pacer_home()).unwrap() == 0
    ));
    drop(service);
    quiet(&sb);
}

/// The wrapper's pid is `run.pid` while it runs; after the tracker loses contact it must be
/// gone before the task settles, and no second agent may start in its worktree.
/// The group's members that still run. A zombie has ended and only waits for its parent to
/// collect it: R44's `wrapper_alive` counts it as gone, so the check here does too.
fn group_running(pgid: u32) -> Vec<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,pgid=,stat=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            let mut fields = l.split_whitespace();
            let group = fields.nth(1).and_then(|g| g.parse::<u32>().ok());
            let zombie = fields.next().is_some_and(|stat| stat.starts_with('Z'));
            group == Some(pgid) && !zombie
        })
        .map(str::to_owned)
        .collect()
}

/// Checks once, right after the settle, that no member of the group still runs. A zombie has
/// ended (R44's `wrapper_alive` counts it as gone), so it is ignored rather than waited for.
fn assert_group_gone(pgid: u32, what: &str) {
    let running = group_running(pgid);
    assert!(running.is_empty(), "{what}: {running:?}");
}

fn lost_contact(fault: &str) {
    let sb = setup_with(BOTH, &[("PACER_TEST_TRACK_FAULT", fault)]);
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::Sleep(20000), Act::text("late"), Act::ok("late")]],
            ..Scenario::default()
        },
    );
    codex(&sb, &pacer_acceptance::stubs::codex::Scenario::default());
    // Every agent start is counted: the first attempt's agent is the only one.
    let starts = sb.scratch("agent-starts").join("starts.log");
    let real = fs::read_to_string(sb.stubs_dir().join("claude")).unwrap();
    sb.stub_script(
        "claude",
        &real.replacen(
            "*stream-json*) ",
            &format!("*stream-json*) echo start >> '{}'; ", starts.display()),
            1,
        ),
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &service, &id);
    let first = &t["attempts"][0];
    assert_eq!(first["executor"], "claude-code", "{t}");
    // At settle the first wrapper and its agent's process group are gone, not merely finished.
    let dir = sb.pacer_home().join("runs").join(&id).join("1");
    let pid: u32 = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_group_gone(pid, "the first wrapper outlived its attempt");
    // `child` is JSON: `{pid,pgid,birth,at}`.
    let child: Value = serde_json::from_str(&fs::read_to_string(dir.join("child")).unwrap())
        .expect("the agent's group was recorded");
    let group = child["pgid"].as_u64().unwrap() as u32;
    assert_group_gone(group, "the first agent outlived its attempt");
    let started = fs::read_to_string(&starts).map_or(0, |t| t.lines().count());
    assert_eq!(started, 1, "a second claude agent started: {t}");
    drop(service);
    quiet(&sb);
}

#[test]
fn an_error_frame_stops_the_wrapper_before_the_attempt_settles() {
    lost_contact("error");
}

#[test]
fn a_connect_timeout_stops_the_wrapper_before_the_attempt_settles() {
    lost_contact("connect");
}

/// The Claude stub, recording the compiler wrapper its environment names (#1538 `build_cache`).
fn recording_claude(sb: &Sandbox) -> std::path::PathBuf {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    let scenario = Scenario {
        turns: vec![vec![Act::text("built"), Act::ok("built")]],
        ..Scenario::default()
    };
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let seen = sb.scratch("agent-env").join("wrapper");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) echo \"wrapper=$RUSTC_WRAPPER\" > '{}'; PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            seen.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    seen
}

fn build_cache_run(execution: &str) -> String {
    let sb = setup(&format!("{CLAUDE}execution:\n{execution}"));
    sb.stub("sccache", pacer_acceptance::Recipe::Ok);
    let seen = recording_claude(&sb);
    let service = sb.serve();
    let id = delegate(&sb, &service, "build it");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    let line = fs::read_to_string(seen).unwrap();
    drop(service);
    line.trim().to_owned()
}

#[test]
fn n7_build_cache_points_cargo_at_sccache_unless_it_is_off() {
    let on = build_cache_run("  build_cache: true\n");
    assert!(
        on.starts_with("wrapper=/") && on.ends_with("/sccache"),
        "{on}"
    );
    let default = build_cache_run("  auto_clean: true\n");
    assert!(default.ends_with("/sccache"), "on by default: {default}");
    assert_eq!(build_cache_run("  build_cache: false\n"), "wrapper=");
}

#[test]
fn n7_a_settled_task_gives_up_its_clean_worktree_before_any_review() {
    // A settled task stays open for messages for `messaging.keep_worktree_days` and keeps its
    // checkout meanwhile (the next test); with no retention the clean checkout goes.
    let sb = setup(&format!("{CLAUDE}messaging:\n  keep_worktree_days: 0\n"));
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::text("nothing to change"), Act::ok("done")]],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "look around");
    let t = settled(&sb, &service, &id);
    assert_eq!(t["state"], "done", "{t}");
    // The runner settles on its own thread right after the slot is freed: the checkout (a clean
    // worktree) goes while the task is still unreviewed; the branch and the saved diff stay.
    let worktrees = sb.pacer_home().join("worktrees");
    let gone = || {
        fs::read_dir(&worktrees)
            .into_iter()
            .flatten()
            .flatten()
            .all(|tag| !tag.path().join(&id).exists())
    };
    assert!(
        sb.wait_until(Duration::from_secs(30), gone),
        "the worktree stayed: {:?} {:?}",
        pacer_store::read_activity(
            &pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), 1.0),
            &pacer_store::ActivityOptions::default()
        )
        .map(|a| a.entries),
        fs::read_dir(&worktrees).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
    );
    assert!(t["review"].is_null(), "the task is still unreviewed: {t}");
    drop(service);
}

#[test]
fn n7_a_settled_task_open_for_messages_keeps_its_worktree_and_says_why() {
    let sb = setup(CLAUDE);
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::text("nothing to change"), Act::ok("done")]],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "look around");
    let t = settled(&sb, &service, &id);
    let ctx = pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), 1.0);
    let said = || {
        pacer_store::read_activity(&ctx, &pacer_store::ActivityOptions::default())
            .map(|a| a.entries)
            .unwrap_or_default()
            .iter()
            .filter_map(|e| e["text"].as_str().map(str::to_owned))
            .find(|text| text.starts_with("Settled: kept the worktree: task is open for messages"))
    };
    assert!(
        sb.wait_until(Duration::from_secs(30), || said().is_some()),
        "no settle line"
    );
    assert!(
        std::path::Path::new(t["worktree"].as_str().unwrap()).exists(),
        "{t}"
    );
    drop(service);
}

/// `pipefail` of the brief decides about a pipeline whose first stage fails, as TypeScript reads it.
#[test]
fn a_failing_pipeline_passes_only_without_pipefail() {
    let sb = setup(CLAUDE);
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![Act::text("all done"), Act::ok("all done")]],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    for (pipefail, state) in [(true, "partial"), (false, "done")] {
        let reply = sb.http(
            &service,
            "task.delegate",
            json!({"goal": format!("write a note, {pipefail}"), "repo": sb.repo(),
                "difficulty": "simple", "force": true, "acceptance": "false | true",
                "acceptance_pipefail": pipefail}),
        );
        assert_eq!(reply.status, 200, "{}", reply.body);
        let id = reply.json()["result"]["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let t = settled(&sb, &service, &id);
        assert_eq!(t["state"], state, "pipefail {pipefail}: {t}");
    }
}
