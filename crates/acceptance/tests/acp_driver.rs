#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.21: the ACP driver against the protocol-speaking `opencode` and `grok`
//! stub.
//!
//! D1, E9, E13, E14, E17, W5 and the R11 cursor part run through the real
//! wrapper (`_attempt`, from the `pacer-attempt-drivers` stand-in) with the
//! service's end on the control socket. Single-session scenarios end by the
//! stub exiting after its last prompt, because the control socket has no frame
//! that closes the agent's stdin yet (S1.19 report, open issue 1).
//!
//! Every test runs the stub on a temporary `PATH`, with a temporary `HOME`,
//! XDG directories and `PACER_HOME`. `launchctl` and `systemctl` on that
//! `PATH` are recording stubs; every test checks that neither was called. The
//! real opencode, grok and cursor are never run.

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use pacer_acceptance::stubs::acp::{Act, LOG_ENV, SCENARIO_ENV, Scenario, standard_options};
use pacer_agents::acp::{AcpDriver, USAGE_EXTRACTOR, report};
use pacer_agents::program::resolve_program;
use pacer_exec::client::{AttemptClient, ConnectError};
use pacer_exec::driver::{
    AgentDriver, AgentEvent, AttemptPlan, Coverage, Dir, DriverLaunch, DriverState, HarnessProbe,
    JournalLine, ProfileRecord, RequestKind, RunnerSpec, SessionRef, SessionSpec, Support,
    TaskView, TurnInput, TurnStatus,
};
use pacer_exec::frames::FromWrapper;
use pacer_exec::launch::{self, Launch};
use pacer_exec::procs::Reaper;
use pacer_exec::start::start_attempt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SESSION: &str = "ses_stub_1";

struct World {
    root: tempfile::TempDir,
    bin: PathBuf,
    dir: PathBuf,
    cwd: PathBuf,
    reaper: Reaper,
    wrapper: Option<i32>,
    executor: &'static str,
    /// What the driver's launch asked the service to put in the wrapper's
    /// environment.
    launch_env: BTreeMap<String, String>,
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl World {
    fn new(executor: &'static str, scenario: &Scenario) -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        for d in [
            "bin",
            "home",
            "xdg-config",
            "xdg-data",
            "pacer-home",
            "work",
        ] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let bin = base.join("bin");
        for name in ["opencode", "grok"] {
            std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pacer-stub-acp"), bin.join(name))
                .unwrap();
        }
        let calls = base.join("service-manager-calls.log");
        for manager in ["launchctl", "systemctl"] {
            executable(
                &bin.join(manager),
                &format!(
                    "#!/bin/sh\necho \"{manager} $*\" >> '{}'\nexit 0\n",
                    calls.display()
                ),
            );
        }
        std::fs::write(base.join("scenario.json"), scenario.to_json().to_string()).unwrap();
        Self {
            dir: base.join("runs/t1/1"),
            cwd: base.join("work"),
            bin,
            root,
            reaper: Reaper::default(),
            wrapper: None,
            executor,
            launch_env: BTreeMap::new(),
        }
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.bin.display())
    }

    /// The wrapper's environment: the sandbox plus what the driver's launch
    /// asked for.
    fn env(&self) -> BTreeMap<String, String> {
        let base = self.root.path();
        let s = |p: PathBuf| p.display().to_string();
        let mut env = BTreeMap::from([
            ("PATH".into(), self.path()),
            ("LANG".into(), "C".into()),
            ("HOME".into(), s(base.join("home"))),
            ("XDG_CONFIG_HOME".into(), s(base.join("xdg-config"))),
            ("XDG_DATA_HOME".into(), s(base.join("xdg-data"))),
            ("PACER_HOME".into(), s(base.join("pacer-home"))),
            (SCENARIO_ENV.into(), s(base.join("scenario.json"))),
            (LOG_ENV.into(), s(base.join("stub.log"))),
        ]);
        env.extend(self.launch_env.clone());
        env
    }

    fn runner(&self, model: Option<&str>) -> RunnerSpec {
        RunnerSpec {
            executor: self.executor.into(),
            model: model.map(str::to_string),
            account_env: BTreeMap::new(),
        }
    }

    /// The driver's argv with the program resolved on the sandbox `PATH`.
    fn argv(&mut self, session: SessionSpec, model: Option<&str>) -> (Vec<String>, SessionSpec) {
        let spec = AcpDriver::default()
            .launch(
                &TaskView {
                    cwd: self.cwd.display().to_string(),
                    ..TaskView::default()
                },
                &self.runner(model),
                &AttemptPlan {
                    attempt: 1,
                    session,
                    launch: DriverLaunch::autonomous(),
                },
            )
            .unwrap();
        self.launch_env = spec.env.clone();
        let mut argv = spec.argv;
        let program = resolve_program(&argv[0], &self.path()).unwrap();
        assert!(
            program.starts_with(&self.bin),
            "the stub, never a real agent"
        );
        argv[0] = program.display().to_string();
        (argv, spec.session)
    }

    fn start(&mut self, session: SessionSpec) {
        self.start_with(session, None);
    }

    fn start_with(&mut self, session: SessionSpec, model: Option<&str>) {
        let (argv, session) = self.argv(session, model);
        let launch = Launch {
            driver: "acp".into(),
            argv,
            cwd: self.cwd.clone(),
            env_names: Default::default(),
            profile: ProfileRecord::Autonomous,
            session,
            socket: PathBuf::new(),
            umask: None,
            secrets: false,
            journal_cap_bytes: None,
            stop_grace_ms: Some(2_000),
        };
        launch::prepare(&self.dir, launch).unwrap();
        let started = start_attempt(
            Path::new(env!("CARGO_BIN_EXE_pacer-attempt-drivers")),
            &self.dir,
            &self.env(),
            None,
            Some(&self.reaper),
        )
        .unwrap();
        self.wrapper = Some(started.pid);
    }

    fn attach(&self) -> AttemptClient {
        let socket = Launch::read(&self.dir).unwrap().socket;
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            match AttemptClient::connect(&socket) {
                Ok(mut c) => {
                    c.hello(0).unwrap();
                    return c;
                }
                Err(ConnectError::Absent | ConnectError::Refused) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("connect: {e:?}"),
            }
        }
    }

    fn wait_started(&self) -> String {
        // `started` is written first, then the session id.
        wait_until("started", || {
            self.dir.join("started").exists() && self.dir.join("harness-session").exists()
        });
        std::fs::read_to_string(self.dir.join("harness-session")).unwrap()
    }

    fn journal(&self) -> Vec<JournalLine> {
        std::fs::read_to_string(self.dir.join("protocol.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn stub_log(&self) -> Vec<Value> {
        std::fs::read_to_string(self.root.path().join("stub.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn decisions(&self) -> Vec<Value> {
        self.stub_log()
            .into_iter()
            .filter_map(|e| e.get("decision").cloned())
            .collect()
    }

    fn prompts(&self) -> Vec<Value> {
        self.stub_log()
            .into_iter()
            .filter(|e| e.get("prompt").is_some())
            .collect()
    }

    fn assert_clean(&self) {
        let calls = self.root.path().join("service-manager-calls.log");
        assert!(
            !calls.exists(),
            "a service manager was called: {}",
            std::fs::read_to_string(&calls).unwrap_or_default()
        );
        let first = &self.stub_log()[0];
        let env = self.env();
        assert_eq!(first["name"], self.executor);
        assert_eq!(first["home"], env["HOME"].as_str());
        assert_eq!(first["xdg_config_home"], env["XDG_CONFIG_HOME"].as_str());
        assert_eq!(first["xdg_data_home"], env["XDG_DATA_HOME"].as_str());
        assert_eq!(first["pacer_home"], env["PACER_HOME"].as_str());
        // No token, grant or key reached the agent.
        let allowed = ["PACER_HOME", LOG_ENV, SCENARIO_ENV];
        for var in first["pacer_vars"].as_array().unwrap() {
            assert!(allowed.contains(&var.as_str().unwrap()), "{var}");
        }
    }

    fn exit_code(&self) -> i32 {
        wait_until("exit", || self.dir.join("exit").exists());
        std::fs::read_to_string(self.dir.join("exit"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
}

impl Drop for World {
    /// Signals only what this test started: the agent group in `child` and
    /// the wrapper's session.
    fn drop(&mut self) {
        let pgid = std::fs::read(self.dir.join("child"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|c| c["pgid"].as_i64());
        if let Some(pgid) = pgid {
            let _ = killpg(Pid::from_raw(pgid as i32), Signal::SIGKILL);
        }
        if let Some(pid) = self.wrapper {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        self.reaper.poll();
    }
}

fn wait_until(what: &str, mut pred: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if pred() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

/// What the service does for one attempt: send the prompts in order, one
/// after each completed turn, fold every line, until the wrapper exits.
struct Run {
    events: Vec<AgentEvent>,
    state: DriverState,
    code: i32,
}

fn serve(w: &World, client: &mut AttemptClient, prompts: &[&str]) -> Run {
    serve_until(w, client, prompts, |_, _| false)
}

/// As [`serve`]; `on_events` sees each batch of new events and may stop the
/// attempt by returning true (once).
fn serve_until(
    w: &World,
    client: &mut AttemptClient,
    prompts: &[&str],
    mut on_events: impl FnMut(&mut AttemptClient, &[AgentEvent]) -> bool,
) -> Run {
    let driver = AcpDriver::default();
    let session = w.wait_started();
    let mut st = DriverState::default();
    let mut events = Vec::new();
    let mut next = 0usize;
    let mut turn_open = false;
    let mut hooked = false;
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        let Some(frame) = client.next(Duration::from_millis(200)).unwrap() else {
            continue;
        };
        match frame {
            FromWrapper::Live { .. } | FromWrapper::Line(_) => {
                if let FromWrapper::Line(line) = &frame {
                    let new = driver.decode(line, &mut st);
                    if new
                        .iter()
                        .any(|e| matches!(e, AgentEvent::TurnEnded { .. }))
                    {
                        turn_open = false;
                    }
                    if !hooked && on_events(client, &new) {
                        hooked = true;
                    }
                    events.extend(new);
                }
                if !turn_open && next < prompts.len() {
                    turn_open = true;
                    driver
                        .send_turn(
                            client,
                            &SessionRef {
                                id: session.clone(),
                            },
                            &TurnInput {
                                text: prompts[next].into(),
                            },
                        )
                        .unwrap();
                    next += 1;
                }
            }
            FromWrapper::Exit { code, .. } => {
                return Run {
                    events,
                    state: st,
                    code,
                };
            }
            FromWrapper::Error { code, message } => panic!("{code}: {message}"),
        }
    }
    panic!("the attempt did not end; events so far: {events:?}");
}

fn turn_ends(events: &[AgentEvent]) -> Vec<(TurnStatus, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnEnded { status, final_text } => {
                Some((status.clone(), final_text.clone()))
            }
            _ => None,
        })
        .collect()
}

fn answers(w: &World) -> Vec<(Option<String>, String, Option<String>)> {
    w.decisions()
        .iter()
        .map(|d| {
            let o = &d["answer"]["result"]["outcome"];
            (
                d["kind"].as_str().map(str::to_string),
                o["outcome"].as_str().unwrap_or("error").to_string(),
                o["optionId"].as_str().map(str::to_string),
            )
        })
        .collect()
}

// D1 (opencode and grok rows): a task runs end to end through the wrapper
// with the driver: handshake, a prompt, a completed turn, files written.
#[test]
fn d1_each_acp_runner_completes_a_task_through_the_wrapper() {
    for executor in ["opencode", "grok"] {
        let mut w = World::new(
            executor,
            &Scenario {
                exit_after_turns: true,
                ..Scenario::ok("all done")
            },
        );
        w.start(SessionSpec::New { id: None });
        let mut client = w.attach();
        let run = serve(&w, &mut client, &["do the task"]);
        assert_eq!(run.code, 0, "{executor}");
        assert_eq!(
            turn_ends(&run.events),
            [(TurnStatus::Completed, Some("all done".into()))]
        );
        assert_eq!(report(&run.state).as_deref(), Some("all done"));
        assert_eq!(
            std::fs::read_to_string(w.cwd.join("out.txt")).unwrap(),
            "done\n"
        );
        assert_eq!(
            std::fs::read_to_string(w.dir.join("harness-session")).unwrap(),
            SESSION
        );
        assert!(w.dir.join("protocol.jsonl").exists());
        assert!(run.events.iter().any(|e| matches!(
            e,
            AgentEvent::SessionStarted { id, .. } if id == SESSION
        )));
        // The argv the stub saw, and the config the launch asked for.
        let first = &w.stub_log()[0];
        let argv: Vec<&str> = first["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        match executor {
            "opencode" => {
                assert_eq!(argv[1..3], ["acp", "--cwd"]);
                let config: Value =
                    serde_json::from_str(first["opencode_config"].as_str().unwrap()).unwrap();
                assert_eq!(config, json!({"default_agent": "build"}));
            }
            _ => {
                assert_eq!(argv[1], "--cwd");
                assert_eq!(argv[3..], ["agent", "stdio"]);
                assert!(first["opencode_config"].is_null());
            }
        }
        // `initialize` offered no file system and no terminal, and
        // `session/new` no MCP servers (the stub refuses otherwise).
        let journal = w.journal();
        let init = journal
            .iter()
            .find(|l| l.dir == Dir::In && l.msg["method"] == "initialize")
            .unwrap();
        assert_eq!(init.msg["params"]["clientCapabilities"]["terminal"], false);
        assert_eq!(
            init.msg["params"]["clientCapabilities"]["fs"],
            json!({"readTextFile": false, "writeTextFile": false})
        );
        let new = w
            .stub_log()
            .into_iter()
            .find_map(|e| e.get("session_new").cloned());
        assert_eq!(new.unwrap()["mcpServers"], json!([]));
        w.assert_clean();
    }
}

// E13 (ACP part): `allow_once` for the approved kinds, `reject_once` for
// switch_mode, unknown and missing kinds and for a request without
// `allow_once`; never an `allow_always` option. The wrapper answers without
// the service.
#[test]
fn e13_permission_kinds_follow_the_autonomous_profile() {
    let mut turn: Vec<Act> = [
        "read", "edit", "delete", "move", "search", "execute", "think", "fetch", "other",
    ]
    .iter()
    .map(|k| Act::tool(k, k))
    .collect();
    turn.push(Act::tool("switch_mode", "plan mode"));
    turn.push(Act::tool("teleport", "unknown kind"));
    turn.push(Act::Permission {
        kind: None,
        title: "no kind".into(),
        options: standard_options(),
    });
    turn.push(Act::Permission {
        kind: Some("edit".into()),
        title: "no allow_once".into(),
        options: json!([
            {"optionId": "always", "kind": "allow_always", "name": "Always"},
            {"optionId": "reject", "kind": "reject_once", "name": "Reject"},
        ]),
    });
    turn.push(Act::text("done"));
    turn.push(Act::end());
    let mut w = World::new(
        "opencode",
        &Scenario {
            turns: vec![turn],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let run = serve(&w, &mut client, &["go"]);
    assert_eq!(run.code, 0);
    let got = answers(&w);
    assert_eq!(got.len(), 13);
    for (kind, outcome, option) in &got[..9] {
        assert_eq!(
            (outcome.as_str(), option.as_deref()),
            ("selected", Some("once")),
            "{kind:?}"
        );
    }
    for (kind, outcome, option) in &got[9..] {
        assert_eq!(
            (outcome.as_str(), option.as_deref()),
            ("selected", Some("reject")),
            "{kind:?}"
        );
    }
    // Never an allow_always, never a session grant.
    assert!(!got.iter().any(|g| g.2.as_deref() == Some("always")));
    // The wrapper wrote each answer, in order, before any service message:
    // every journaled permission request has exactly one answer.
    let journal = w.journal();
    let requests = journal
        .iter()
        .filter(|l| l.dir == Dir::Out && l.msg["method"] == "session/request_permission")
        .count();
    let replies = journal
        .iter()
        .filter(|l| {
            l.dir == Dir::In
                && l.msg["method"].is_null()
                && l.msg["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("perm-"))
        })
        .count();
    assert_eq!((requests, replies), (13, 13));
    // The fold saw each request open and resolve.
    let opened = run
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AgentEvent::Request {
                    kind: RequestKind::Permission,
                    ..
                }
            )
        })
        .count();
    let resolved = run
        .events
        .iter()
        .filter(|e| matches!(e, AgentEvent::RequestResolved { .. }))
        .count();
    assert_eq!((opened, resolved), (13, 13));
    assert_eq!(turn_ends(&run.events)[0].0, TurnStatus::Completed);
    w.assert_clean();
}

// E14: drift. An unknown agent request (here the file system the driver did
// not offer) gets a method-not-found error, the turn continues, and the fold
// records the request.
#[test]
fn e14_an_unknown_request_gets_an_error_and_the_turn_continues() {
    let mut w = World::new(
        "grok",
        &Scenario {
            turns: vec![vec![
                Act::Request("fs/read_text_file".into()),
                Act::Request("terminal/create".into()),
                Act::text("after drift"),
                Act::end(),
            ]],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let run = serve(&w, &mut client, &["go"]);
    assert_eq!(run.code, 0);
    let decisions = w.decisions();
    assert_eq!(decisions.len(), 2);
    for d in &decisions {
        assert_eq!(d["answer"]["error"]["code"], -32601, "{d}");
        assert!(d["answer"].get("result").is_none());
    }
    let drift = run
        .events
        .iter()
        .filter(
            |e| matches!(e, AgentEvent::Request { summary, .. } if summary.starts_with("drift:")),
        )
        .count();
    assert_eq!(drift, 2);
    assert_eq!(
        turn_ends(&run.events),
        [(TurnStatus::Completed, Some("after drift".into()))]
    );
    w.assert_clean();
}

// E17: ACP stop while a prompt runs. `session/cancel` is sent as a
// notification, a permission request that races it is answered `cancelled`,
// the prompt ends `cancelled` and the turn is Interrupted.
#[test]
fn e17_stop_sends_cancel_and_answers_a_racing_request_cancelled() {
    let mut w = World::new(
        "opencode",
        &Scenario {
            turns: vec![vec![
                Act::text("working"),
                Act::WaitCancel {
                    permission_on_cancel: true,
                },
            ]],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let mut stopped = false;
    let run = serve_until(&w, &mut client, &["go"], |c, new| {
        if !stopped && new.iter().any(|e| matches!(e, AgentEvent::Progress { .. })) {
            stopped = true;
            c.stop(5_000).unwrap();
        }
        stopped
    });
    assert!(stopped);
    assert_eq!(run.code, 0, "the agent ended on the cancel, not a signal");
    assert_eq!(turn_ends(&run.events)[0].0, TurnStatus::Interrupted);
    // `session/cancel` is a notification with the session id, written by the
    // wrapper.
    let journal = w.journal();
    let cancel = journal
        .iter()
        .find(|l| l.dir == Dir::In && l.msg["method"] == "session/cancel")
        .expect("session/cancel");
    assert!(cancel.msg.get("id").is_none());
    assert_eq!(cancel.msg["params"]["sessionId"], SESSION);
    // The request that raced the cancel was answered `cancelled`.
    assert_eq!(
        answers(&w),
        [(Some("edit".into()), "cancelled".into(), None)]
    );
    // Every request in the journal has an answer.
    let asked = journal
        .iter()
        .filter(|l| l.dir == Dir::Out && l.msg["method"] == "session/request_permission")
        .count();
    let answered = journal
        .iter()
        .filter(|l| {
            l.dir == Dir::In
                && l.msg["method"].is_null()
                && l.msg.get("result").is_some()
                && l.msg["id"].as_str().is_some_and(|i| i.starts_with("perm-"))
        })
        .count();
    assert_eq!((asked, answered), (1, 1));
    w.assert_clean();
}

// E9: usage. `usage_update` and the prompt result give `acp@1` partial
// coverage.
#[test]
fn e9_usage_is_partial_and_carries_the_acp_extractor() {
    let mut w = World::new(
        "opencode",
        &Scenario {
            turns: vec![vec![
                Act::text("counted"),
                Act::Usage {
                    used: 5_000,
                    size: 200_000,
                    cost: Some(0.01),
                },
                Act::end(),
            ]],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let run = serve(&w, &mut client, &["go"]);
    assert_eq!(run.code, 0);
    assert_eq!(USAGE_EXTRACTOR, "acp@1");
    let usages: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage {
                tokens,
                cost,
                coverage,
            } => Some((tokens.clone(), *cost, *coverage)),
            _ => None,
        })
        .collect();
    assert_eq!(usages.len(), 2, "{usages:?}");
    assert_eq!(usages[0].0["context_used"], 5_000);
    assert_eq!(usages[0].1, Some(0.01));
    assert_eq!(usages[1].0["input"], 120);
    assert_eq!(usages[1].0["output"], 40);
    assert!(usages.iter().all(|u| u.2 == Coverage::Partial));
    w.assert_clean();
}

// W5 (ACP): no question request exists. A turn that ends with a question is
// answered by the next prompt on the same process and session.
#[test]
fn w5_a_final_text_question_is_answered_by_the_next_prompt_on_the_same_process() {
    let mut w = World::new(
        "opencode",
        &Scenario {
            turns: vec![
                vec![
                    Act::text("Which database should I use, SQLite or Postgres?"),
                    Act::end(),
                ],
                vec![
                    Act::WriteFile {
                        path: "out.txt".into(),
                        text: "sqlite\n".into(),
                    },
                    Act::text("using SQLite"),
                    Act::end(),
                ],
            ],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let run = serve(&w, &mut client, &["do the task", "SQLite"]);
    assert_eq!(run.code, 0);
    let ends = turn_ends(&run.events);
    assert_eq!(ends.len(), 2);
    // The first turn completed with the question as its final text: the
    // service reads it as needs_input (R41).
    assert_eq!(ends[0].0, TurnStatus::Completed);
    assert!(ends[0].1.as_deref().unwrap().ends_with('?'));
    assert_eq!(ends[1].1.as_deref(), Some("using SQLite"));
    assert_eq!(report(&run.state).as_deref(), Some("using SQLite"));
    // One agent process, one session, two prompts.
    let starts = w
        .stub_log()
        .iter()
        .filter(|e| e.get("argv").is_some())
        .count();
    assert_eq!(starts, 1);
    let prompts = w.prompts();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0]["session"], SESSION);
    assert_eq!(prompts[1]["session"], SESSION);
    assert_eq!(prompts[1]["prompt"], "SQLite");
    assert_eq!(
        std::fs::read_to_string(w.cwd.join("out.txt")).unwrap(),
        "sqlite\n"
    );
    w.assert_clean();
}

// W5 (ACP, after the process is gone): the answer resumes the session with
// `session/load`. The agent replays history as updates but does not
// rehydrate, so the service replays the brief and history in the prompt.
#[test]
fn w5_resume_loads_the_session_and_the_replayed_updates_are_not_the_report() {
    let mut w = World::new(
        "opencode",
        &Scenario {
            replay: vec!["an earlier turn, replayed".into()],
            turns: vec![vec![Act::text("continued with SQLite"), Act::end()]],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::Resume { id: SESSION.into() });
    let mut client = w.attach();
    // What the service builds when the session lacks "rehydrates": the
    // brief, the history and the answer.
    let replayed = "BRIEF: do the task\nHISTORY: asked which database\nANSWER: SQLite";
    let run = serve(&w, &mut client, &[replayed]);
    assert_eq!(run.code, 0);
    let caps = run
        .events
        .iter()
        .find_map(|e| match e {
            AgentEvent::SessionStarted {
                id, capabilities, ..
            } if id == SESSION => Some(capabilities.clone()),
            _ => None,
        })
        .expect("a session start");
    assert!(caps.contains(&"session_loaded".to_string()));
    assert!(
        !caps.contains(&"rehydrates".to_string()),
        "replay is needed"
    );
    let load = w
        .stub_log()
        .into_iter()
        .find_map(|e| e.get("session_load").cloned())
        .unwrap();
    assert_eq!(load["sessionId"], SESSION);
    assert_eq!(load["mcpServers"], json!([]));
    assert_eq!(w.prompts()[0]["prompt"], replayed);
    // The replayed chunk was not part of the turn.
    assert_eq!(
        turn_ends(&run.events),
        [(TurnStatus::Completed, Some("continued with SQLite".into()))]
    );
    assert_eq!(
        std::fs::read_to_string(w.dir.join("harness-session")).unwrap(),
        SESSION
    );
    w.assert_clean();
}

// A resume the agent cannot load starts a new session: the new id is the
// harness session, and no load is reported.
#[test]
fn a_refused_load_falls_back_to_a_new_session() {
    let mut w = World::new(
        "grok",
        &Scenario {
            session_id: "ses_fresh".into(),
            turns: vec![vec![Act::text("fresh"), Act::end()]],
            exit_after_turns: true,
            ..Scenario::default()
        },
    );
    w.start(SessionSpec::Resume {
        id: "ses_gone".into(),
    });
    let mut client = w.attach();
    let run = serve(&w, &mut client, &["go"]);
    assert_eq!(run.code, 0);
    assert_eq!(
        std::fs::read_to_string(w.dir.join("harness-session")).unwrap(),
        "ses_fresh"
    );
    assert!(run.events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionStarted { id, capabilities, .. }
            if id == "ses_fresh" && !capabilities.contains(&"session_loaded".to_string())
    )));
    w.assert_clean();
}

// The model: opencode takes it from its config and a session config option,
// and an agent that does not take it fails the handshake.
#[test]
fn the_model_reaches_opencode_through_config_and_a_checked_config_option() {
    let mut w = World::new(
        "opencode",
        &Scenario {
            exit_after_turns: true,
            ..Scenario::ok("modelled")
        },
    );
    w.start_with(SessionSpec::New { id: None }, Some("provider/model-1"));
    let mut client = w.attach();
    let run = serve(&w, &mut client, &["go"]);
    assert_eq!(run.code, 0);
    let first = &w.stub_log()[0];
    let config: Value = serde_json::from_str(first["opencode_config"].as_str().unwrap()).unwrap();
    assert_eq!(
        config,
        json!({"default_agent": "build", "model": "provider/model-1"})
    );
    let set = w
        .stub_log()
        .into_iter()
        .find_map(|e| e.get("set_config_option").cloned())
        .unwrap();
    assert_eq!(set["configId"], "model");
    assert_eq!(set["value"], "provider/model-1");
    w.assert_clean();

    let mut bad = World::new(
        "opencode",
        &Scenario {
            model_reported: Some("free-default".into()),
            ..Scenario::default()
        },
    );
    bad.start_with(SessionSpec::New { id: None }, Some("provider/model-1"));
    bad.exit_code();
    let failure: Value =
        serde_json::from_slice(&std::fs::read(bad.dir.join("failure")).unwrap()).unwrap();
    assert_eq!(failure["code"], "handshake_failed");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("free-default")
    );
    assert!(!bad.dir.join("started").exists());
    bad.assert_clean();
}

// A refused `initialize` and an unsupported protocol version fail the
// handshake: no `started`, and the failure says why.
#[test]
fn a_refused_initialize_or_an_unsupported_version_fails_the_handshake() {
    for (scenario, needle) in [
        (
            Scenario {
                refuse_initialize: true,
                ..Scenario::default()
            },
            "initialize refused",
        ),
        (
            Scenario {
                protocol_version: 2,
                ..Scenario::default()
            },
            "protocol version 2",
        ),
    ] {
        let mut w = World::new("grok", &scenario);
        w.start(SessionSpec::New { id: None });
        w.exit_code();
        assert!(!w.dir.join("started").exists());
        let failure: Value =
            serde_json::from_slice(&std::fs::read(w.dir.join("failure")).unwrap()).unwrap();
        assert_eq!(failure["code"], "handshake_failed");
        assert!(
            failure["message"].as_str().unwrap().contains(needle),
            "{failure}"
        );
        w.assert_clean();
    }
}

// R11 (cursor part): cursor is ACP-listed but its argv is not verified in
// this build, so the runner is excluded with the R38 message. No cursor
// binary is on the test PATH and none is ever run.
#[test]
fn r11_an_unverified_cursor_runner_is_excluded_and_never_launched() {
    let w = World::new("cursor", &Scenario::default());
    assert!(!w.bin.join("cursor").exists() && !w.bin.join("cursor-agent").exists());
    let d = AcpDriver::default();
    assert_eq!(
        d.supports(&w.runner(None), &HarnessProbe::default()),
        Support::No("cursor ACP not verified in this build".into())
    );
    for executor in ["cursor", "cursor-agent"] {
        let r = RunnerSpec {
            executor: executor.into(),
            ..w.runner(None)
        };
        let launched = d.launch(
            &TaskView {
                cwd: w.cwd.display().to_string(),
                ..TaskView::default()
            },
            &r,
            &AttemptPlan {
                attempt: 1,
                session: SessionSpec::New { id: None },
                launch: DriverLaunch::autonomous(),
            },
        );
        assert!(launched.is_err(), "{executor}");
    }
    // And the real registry knows the driver for the two verified runners.
    assert!(pacer_agents::registry().get("acp").is_some());
}
