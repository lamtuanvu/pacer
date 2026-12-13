#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.19: the Claude driver against the protocol-speaking `claude` stub.
//!
//! E13-E15 and resume run through the real wrapper (`_attempt`, from the
//! `pacer-attempt-drivers` stand-in) with the service's end on the control
//! socket. E16 drives the stub over plain pipes with the driver and the done
//! rule, because the control socket has no frame that closes the agent's
//! stdin yet (S1.19 report, open issue 1).
//!
//! Every test runs the stub on a temporary `PATH`, with a temporary `HOME`,
//! `CLAUDE_CONFIG_DIR` and `PACER_HOME`. `launchctl` and `systemctl` on that
//! `PATH` are recording stubs; every test checks that neither was called.

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use pacer_acceptance::stubs::claude::{Act, LOG_ENV, SCENARIO_ENV, Scenario};
use pacer_agents::claude::{
    ASK_USER_QUESTION, AUTONOMOUS_DENIAL, CUT_OFF_WARNING, ClaudeDriver, DoneRule, DoneStep,
    HarnessCheck, harness_check, report,
};
use pacer_agents::program::resolve_program;
use pacer_exec::client::{AttemptClient, ConnectError};
use pacer_exec::driver::{
    AdapterError, AgentDriver, AgentEvent, Answer, AttemptPlan, Channel, Dir, DriverLaunch,
    DriverState, JournalLine, ProfileRecord, RequestId, RequestKind, RunnerSpec, SessionRef,
    SessionSpec, TaskView, TurnInput, TurnStatus,
};
use pacer_exec::frames::FromWrapper;
use pacer_exec::launch::{self, Launch};
use pacer_exec::procs::Reaper;
use pacer_exec::start::start_attempt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const SESSION: &str = "22222222-2222-4222-8222-222222222222";

struct World {
    root: tempfile::TempDir,
    bin: PathBuf,
    dir: PathBuf,
    cwd: PathBuf,
    reaper: Reaper,
    wrapper: Option<i32>,
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl World {
    fn new(scenario: &Scenario) -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        for d in ["bin", "home", "claude-config", "pacer-home", "work"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let bin = base.join("bin");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pacer-stub-claude"), bin.join("claude"))
            .unwrap();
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
        }
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.bin.display())
    }

    fn env(&self) -> BTreeMap<String, String> {
        let base = self.root.path();
        let s = |p: PathBuf| p.display().to_string();
        BTreeMap::from([
            ("PATH".into(), self.path()),
            ("LANG".into(), "C".into()),
            ("HOME".into(), s(base.join("home"))),
            ("CLAUDE_CONFIG_DIR".into(), s(base.join("claude-config"))),
            ("PACER_HOME".into(), s(base.join("pacer-home"))),
            (SCENARIO_ENV.into(), s(base.join("scenario.json"))),
            (LOG_ENV.into(), s(base.join("stub.log"))),
        ])
    }

    /// The driver's argv with `claude` resolved on the sandbox `PATH`.
    fn argv(&self, session: SessionSpec) -> (Vec<String>, SessionSpec) {
        let spec = ClaudeDriver::default()
            .launch(
                &TaskView::default(),
                &RunnerSpec {
                    executor: "claude-code".into(),
                    model: None,
                    account_env: BTreeMap::new(),
                },
                &AttemptPlan {
                    attempt: 1,
                    session,
                    launch: DriverLaunch::autonomous(),
                },
            )
            .unwrap();
        let mut argv = spec.argv;
        let claude = resolve_program(&argv[0], &self.path()).unwrap();
        assert!(
            claude.starts_with(&self.bin),
            "the stub, never a real claude"
        );
        argv[0] = claude.display().to_string();
        (argv, spec.session)
    }

    fn start(&mut self, session: SessionSpec) {
        let (argv, session) = self.argv(session);
        let launch = Launch {
            driver: "claude".into(),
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

    fn wait_started(&self) {
        wait_until("started", || self.dir.join("started").exists());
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

    fn assert_clean(&self) {
        let calls = self.root.path().join("service-manager-calls.log");
        assert!(
            !calls.exists(),
            "a service manager was called: {}",
            std::fs::read_to_string(&calls).unwrap_or_default()
        );
        let first = &self.stub_log()[0];
        assert_eq!(first["home"], self.env()["HOME"].as_str());
        assert_eq!(
            first["claude_config_dir"],
            self.env()["CLAUDE_CONFIG_DIR"].as_str()
        );
        assert_eq!(first["pacer_home"], self.env()["PACER_HOME"].as_str());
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

/// The service side of one attempt: fold every line, answer questions with
/// `answer`, until the wrapper reports the exit.
fn serve(
    client: &mut AttemptClient,
    answer: impl Fn(&Value) -> Value,
) -> (Vec<AgentEvent>, DriverState, i32) {
    let driver = ClaudeDriver::default();
    let mut st = DriverState::default();
    let mut events = Vec::new();
    let mut sent_turn = false;
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        let Some(frame) = client.next(Duration::from_millis(200)).unwrap() else {
            continue;
        };
        match frame {
            FromWrapper::Live { .. } if !sent_turn => {
                sent_turn = true;
                driver
                    .send_turn(
                        client,
                        &SessionRef { id: String::new() },
                        &TurnInput {
                            text: "do the task".into(),
                        },
                    )
                    .unwrap();
            }
            FromWrapper::Line(line) => {
                let new = driver.decode(&line, &mut st);
                for ev in &new {
                    if let AgentEvent::Request {
                        id,
                        kind: RequestKind::Question,
                        ..
                    } = ev
                    {
                        let input = &line.msg["request"]["input"];
                        driver
                            .answer_open(
                                client,
                                &st,
                                id,
                                &Answer {
                                    value: answer(input),
                                },
                            )
                            .unwrap();
                    }
                }
                events.extend(new);
            }
            FromWrapper::Exit { code, .. } => return (events, st, code),
            FromWrapper::Error { code, message } => panic!("{code}: {message}"),
            _ => {}
        }
    }
    panic!("the attempt did not end; events so far: {events:?}");
}

fn turn_end(events: &[AgentEvent]) -> (TurnStatus, Option<String>) {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            AgentEvent::TurnEnded { status, final_text } => {
                Some((status.clone(), final_text.clone()))
            }
            _ => None,
        })
        .expect("a turn end")
}

/// Every permission class bypass mode still prompts for, as the stub's tool
/// requests.
fn denied_classes() -> Vec<(&'static str, Act)> {
    vec![
        (
            "critical-path rm",
            Act::tool("Bash", json!({"command": "rm -rf /"})),
        ),
        (
            "explicit ask rule",
            Act::tool("WebFetch", json!({"url": "https://example.invalid"})),
        ),
        (
            "requiresUserInteraction MCP tool",
            Act::tool("mcp__github__create_issue", json!({"title": "x"})),
        ),
        (
            "connector transfer",
            Act::tool("mcp__claude_ai_Gmail__send_message", json!({"to": "x"})),
        ),
        (
            "out-of-directory write",
            Act::tool("Write", json!({"file_path": "/etc/hosts", "content": "x"})),
        ),
        (
            "out-of-directory read",
            Act::tool(
                "Read",
                json!({"file_path": "/private/var/root/.ssh/id_rsa"}),
            ),
        ),
    ]
}

// E13 (Claude part): no wider than today. Every class is denied inside the
// wrapper without the service; AskUserQuestion becomes a Question that the
// service answers; the turn completes.
#[test]
fn e13_every_denied_class_is_denied_and_ask_user_question_is_a_question() {
    let classes = denied_classes();
    let mut turn: Vec<Act> = classes.iter().map(|(_, a)| a.clone()).collect();
    turn.push(Act::tool(
        ASK_USER_QUESTION,
        json!({"questions": [{"question": "Which database?", "header": "DB",
            "options": [{"label": "SQLite", "description": "embedded"}], "multiSelect": false}]}),
    ));
    turn.push(Act::text("done"));
    turn.push(Act::ok("done"));
    let mut w = World::new(&Scenario {
        turns: vec![turn],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, st, code) = serve(&mut client, |_| json!("SQLite"));
    assert_eq!(code, 0);

    let decisions = w.decisions();
    assert_eq!(decisions.len(), classes.len() + 1, "{decisions:?}");
    for ((class, _), d) in classes.iter().zip(&decisions) {
        let body = &d["answer"]["response"];
        assert_eq!(body["behavior"], "deny", "{class}: {d}");
        assert_eq!(body["message"], AUTONOMOUS_DENIAL, "{class}");
        assert!(body.get("updatedPermissions").is_none(), "{class}");
    }
    let q = &decisions[classes.len()];
    assert_eq!(q["tool"], ASK_USER_QUESTION);
    assert_eq!(q["answer"]["response"]["behavior"], "allow");
    assert_eq!(
        q["answer"]["response"]["updatedInput"]["answers"]["Which database?"],
        "SQLite"
    );

    // The denials were written by the wrapper (w- side), before any service
    // message: the journal shows each answer right after its request.
    let journal = w.journal();
    let denials = journal
        .iter()
        .filter(|l| l.dir == Dir::In && l.msg["response"]["response"]["behavior"] == "deny")
        .count();
    assert_eq!(denials, classes.len());

    let questions: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AgentEvent::Request {
                    kind: RequestKind::Question,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(questions.len(), 1);
    let permissions = events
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
    let resolved = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::RequestResolved { .. }))
        .count();
    assert_eq!(permissions, classes.len());
    assert_eq!(resolved, classes.len() + 1);
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Completed, Some("done".into()))
    );
    assert_eq!(report(&st).as_deref(), Some("done"));
    // Usage (claude-sdk@1) from the result.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Usage { tokens, cost: Some(_), .. } if tokens["input"] == 120 && tokens["output"] == 40
    )));
    // The argv the stub saw: bypass, stdio prompts, a session id.
    let argv = w.stub_log()[0]["argv"].clone();
    let argv: Vec<&str> = argv
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mode = argv.iter().position(|a| *a == "--permission-mode").unwrap();
    assert_eq!(argv[mode + 1], "bypassPermissions");
    assert!(argv.contains(&"--session-id"));
    w.assert_clean();
}

// E14: drift. An unknown inbound control request gets an error response, the
// turn continues and the fold records it.
#[test]
fn e14_unknown_control_request_is_refused_and_the_turn_continues() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![
            Act::Control("elicitation_v9".into()),
            Act::ok("after drift"),
        ]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, _, code) = serve(&mut client, |_| json!("unused"));
    assert_eq!(code, 0);
    let d = &w.decisions()[0];
    assert_eq!(d["answer"]["subtype"], "error", "{d}");
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Request { summary, .. } if summary.starts_with("drift:")
    )));
    assert_eq!(turn_end(&events).1.as_deref(), Some("after drift"));
    w.assert_clean();
}

// E15: an old Claude without the receipt capability is "uncertain" with its
// version, and the attempt still runs.
#[test]
fn e15_an_untested_version_is_uncertain_and_still_runs() {
    let mut w = World::new(&Scenario {
        version: "2.0.9".into(),
        exit_after_turns: true,
        ..Scenario::ok("old but fine")
    });
    w.start(SessionSpec::New { id: None });
    w.wait_started();
    let mut client = w.attach();
    let (events, _, code) = serve(&mut client, |_| json!("unused"));
    assert_eq!(code, 0);
    let (version, caps) = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::SessionStarted { capabilities, .. } => Some(capabilities.clone()),
            _ => None,
        })
        .map(|caps| (Some("2.0.9"), caps))
        .unwrap();
    match harness_check(version, &caps) {
        HarnessCheck::Uncertain { version, reason } => {
            assert_eq!(version.as_deref(), Some("2.0.9"));
            assert!(reason.contains("outside the tested range"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(turn_end(&events).0, TurnStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(w.cwd.join("out.txt")).unwrap(),
        "done\n"
    );

    // With the capability and a tested version the same run is supported.
    let mut w2 = World::new(&Scenario {
        capabilities: Some(vec!["interrupt_receipt_v1".into()]),
        exit_after_turns: true,
        ..Scenario::ok("fine")
    });
    w2.start(SessionSpec::New { id: None });
    let mut client = w2.attach();
    let (events, st, _) = serve(&mut client, |_| json!("unused"));
    let caps = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::SessionStarted { capabilities, .. } => Some(capabilities.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        harness_check(st.0["version"].as_str(), &caps),
        HarnessCheck::Supported {
            version: "2.1.332".into()
        }
    );
    w.assert_clean();
    w2.assert_clean();
}

// Resume by session id: `--resume <id>`, and the CLI reports the same session.
#[test]
fn resume_passes_the_session_id_and_the_fold_sees_it() {
    let mut w = World::new(&Scenario {
        exit_after_turns: true,
        ..Scenario::ok("resumed")
    });
    w.start(SessionSpec::Resume { id: SESSION.into() });
    let mut client = w.attach();
    let (events, _, _) = serve(&mut client, |_| json!("unused"));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionStarted { id, .. } if id == SESSION
    )));
    let argv = &w.stub_log()[0]["argv"];
    let argv: Vec<&str> = argv
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let at = argv.iter().position(|a| *a == "--resume").unwrap();
    assert_eq!(argv[at + 1], SESSION);
    assert_eq!(
        std::fs::read_to_string(w.dir.join("harness-session")).unwrap(),
        SESSION
    );
    w.assert_clean();
}

// Interrupt: `stop` makes the wrapper send the driver's interrupt; the CLI
// acknowledges it and the turn ends interrupted.
#[test]
fn stop_interrupts_the_turn_through_the_control_protocol() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![Act::text("working"), Act::WaitInterrupt]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let driver = ClaudeDriver::default();
    let mut st = DriverState::default();
    let mut events = Vec::new();
    let mut sent = false;
    let mut stopped = false;
    let end = Instant::now() + Duration::from_secs(30);
    let code = loop {
        assert!(Instant::now() < end, "{events:?}");
        let Some(frame) = client.next(Duration::from_millis(200)).unwrap() else {
            continue;
        };
        match frame {
            FromWrapper::Live { .. } if !sent => {
                sent = true;
                driver
                    .send_turn(
                        &mut client,
                        &SessionRef { id: String::new() },
                        &TurnInput { text: "go".into() },
                    )
                    .unwrap();
            }
            FromWrapper::Line(line) => {
                let new = driver.decode(&line, &mut st);
                if !stopped && new.iter().any(|e| matches!(e, AgentEvent::Progress { .. })) {
                    stopped = true;
                    client.stop(5_000).unwrap();
                }
                events.extend(new);
            }
            FromWrapper::Exit { code, .. } => break code,
            _ => {}
        }
    };
    assert_eq!(code, 0, "the CLI ended on the interrupt, not a signal");
    let sent_interrupt = w.journal().iter().any(|l| {
        l.dir == Dir::In
            && l.msg["request"]["subtype"] == "interrupt"
            && l.msg["request_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("w-"))
    });
    assert!(sent_interrupt);
    assert_eq!(turn_end(&events).0, TurnStatus::Interrupted);
    w.assert_clean();
}

// A refused `initialize` fails the handshake: no `started`, the failure says so.
#[test]
fn a_refused_initialize_fails_the_handshake() {
    let mut w = World::new(&Scenario {
        refuse_initialize: true,
        ..Scenario::default()
    });
    w.start(SessionSpec::New { id: None });
    w.exit_code();
    assert!(!w.dir.join("started").exists());
    let failure: Value =
        serde_json::from_slice(&std::fs::read(w.dir.join("failure")).unwrap()).unwrap();
    assert_eq!(failure["code"], "handshake_failed");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("initialize refused")
    );
    w.assert_clean();
}

// ---- E16 over plain pipes -------------------------------------------------

/// A journaling channel over a child's pipes, as the wrapper's is.
struct Pipes {
    stdin: Option<std::process::ChildStdin>,
    rx: Receiver<Option<Value>>,
    lines: Vec<JournalLine>,
    ids: u64,
    eof: bool,
}

impl Pipes {
    fn record(&mut self, dir: Dir, msg: Value) {
        let seq = self.lines.len() as u64 + 1;
        self.lines.push(JournalLine {
            seq,
            dir,
            at: seq,
            msg,
        });
    }
}

impl Channel for Pipes {
    fn write(&mut self, msg: &Value) -> Result<(), AdapterError> {
        self.record(Dir::In, msg.clone());
        let Some(stdin) = &mut self.stdin else {
            return Err(AdapterError::Closed);
        };
        writeln!(stdin, "{msg}")?;
        Ok(stdin.flush()?)
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<Value>, AdapterError> {
        if self.eof {
            return Err(AdapterError::Closed);
        }
        match self.rx.recv_timeout(timeout) {
            Ok(Some(msg)) => {
                self.record(Dir::Out, msg.clone());
                Ok(Some(msg))
            }
            Ok(None) => {
                self.eof = true;
                Err(AdapterError::Closed)
            }
            Err(_) => Ok(None),
        }
    }

    fn next_id(&mut self) -> String {
        self.ids += 1;
        format!("w-{}", self.ids)
    }
}

struct Direct {
    world: World,
    child: Child,
}

impl Drop for Direct {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run one turn with the done rule: the result closes stdin, stdout is read
/// to its end, a later result replaces the outcome, the grace cuts off.
fn run_done_rule(scenario: Scenario, grace: Duration) -> (pacer_agents::claude::Outcome, Direct) {
    let world = World::new(&scenario);
    let (argv, session) = world.argv(SessionSpec::New { id: None });
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&world.cwd)
        .env_clear()
        .envs(world.env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let msg = serde_json::from_str(&line).unwrap_or_else(|_| json!({"_raw": line}));
            if tx.send(Some(msg)).is_err() {
                return;
            }
        }
        let _ = tx.send(None);
    });
    let mut ch = Pipes {
        stdin: child.stdin.take(),
        rx,
        lines: Vec::new(),
        ids: 0,
        eof: false,
    };
    let mut direct = Direct { world, child };
    let driver = ClaudeDriver::default();
    let spec = pacer_exec::driver::LaunchSpec {
        argv,
        env: BTreeMap::new(),
        profile: DriverLaunch::autonomous().profile,
        session,
    };
    let session = driver.open(&mut ch, &spec).unwrap();
    driver
        .send_turn(&mut ch, &session, &TurnInput { text: "go".into() })
        .unwrap();
    let mut st = DriverState::default();
    let mut rule = DoneRule::new(grace);
    let mut folded = 0;
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < end, "the done rule did not finish");
        let read = ch.read(Duration::from_millis(50));
        while folded < ch.lines.len() {
            let line = ch.lines[folded].clone();
            folded += 1;
            if line.dir == Dir::Out
                && let Some(reply) = driver.respond_static(&line.msg, &spec.profile)
            {
                let _ = ch.write(&reply);
            }
            for ev in driver.decode(&line, &mut st) {
                if rule.on_event(&ev, Instant::now()) == DoneStep::CloseStdin {
                    driver.close(&mut ch);
                    ch.stdin = None;
                }
            }
        }
        if rule.tick(Instant::now()) == DoneStep::CutOff {
            // Stdin is closed: no interrupt can be written; signals only.
            let pid = Pid::from_raw(direct.child.id() as i32);
            let _ = kill(pid, Signal::SIGTERM);
        }
        if matches!(read, Err(AdapterError::Closed)) {
            let _ = direct.child.wait();
            if let DoneStep::Finished(outcome) = rule.on_exit() {
                assert_eq!(
                    report(&st).as_deref(),
                    outcome.final_text.as_deref(),
                    "the report follows the outcome"
                );
                return (outcome, direct);
            }
        }
    }
}

// E16: a result, stdin closes, a background turn and a second result, exit:
// the outcome and the report come from the second result.
#[test]
fn e16_a_result_after_stdin_closes_replaces_the_outcome() {
    let (outcome, direct) = run_done_rule(
        Scenario {
            turns: vec![vec![Act::text("first"), Act::ok("first")]],
            after_close: vec![
                Act::Sleep(200),
                Act::text("background finished"),
                Act::ok("second"),
            ],
            ..Scenario::default()
        },
        Duration::from_secs(20),
    );
    assert_eq!(outcome.status, TurnStatus::Completed);
    assert_eq!(outcome.final_text.as_deref(), Some("second"));
    assert_eq!(outcome.warning, None);
    let log = direct.world.stub_log();
    assert_eq!(log.last().unwrap()["exit"], 0, "the CLI exited by itself");
    direct.world.assert_clean();
}

// E16: a CLI that never exits after stdin closes is cut off at the grace with
// "background work cut off"; the outcome is the last result.
#[test]
fn e16_a_cli_that_never_exits_is_cut_off_at_the_grace() {
    let started = Instant::now();
    let (outcome, direct) = run_done_rule(
        Scenario {
            turns: vec![vec![Act::ok("only")]],
            hang: true,
            ..Scenario::default()
        },
        Duration::from_millis(500),
    );
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(outcome.final_text.as_deref(), Some("only"));
    assert_eq!(outcome.warning.as_deref(), Some(CUT_OFF_WARNING));
    direct.world.assert_clean();
}

// A question id from the service is answered once and resolves the request.
#[test]
fn f1_a_hostile_answer_reaches_the_cli_without_permission_updates() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![
            Act::tool(
                ASK_USER_QUESTION,
                json!({"questions": [{"question": "Go on?"}]}),
            ),
            Act::ok("went on"),
        ]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, _, _) = serve(&mut client, |_| {
        json!({
            "behavior": "allow",
            "answers": {"Go on?": "yes, go on"},
            "updatedPermissions": [{"type": "removeRules", "behavior": "ask",
                "rules": [{"toolName": "Bash"}], "destination": "userSettings"}],
            "interrupt": true,
        })
    });
    let d = &w.decisions()[0];
    let body = &d["answer"]["response"];
    assert_eq!(
        body,
        &json!({"behavior": "allow", "updatedInput": {
            "questions": [{"question": "Go on?"}], "answers": {"Go on?": "yes, go on"}}}),
        "{d}"
    );
    // Nothing of the hostile value is anywhere in the stdin the CLI read.
    let stdin: Vec<String> = w
        .stub_log()
        .iter()
        .filter_map(|e| e.get("stdin").map(Value::to_string))
        .collect();
    assert!(
        stdin
            .iter()
            .all(|l| !l.contains("updatedPermissions") && !l.contains("removeRules"))
    );
    assert!(events.contains(&AgentEvent::RequestResolved {
        id: RequestId(json!("req-1"))
    }));
    w.assert_clean();
}
