#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.20: the Codex driver against the protocol-speaking `codex` stub, through
//! the real wrapper (`_attempt`, from the `pacer-attempt-drivers` stand-in)
//! with the service's end on the control socket.
//!
//! Every test runs the stub on a temporary `PATH`, with a temporary `HOME`,
//! `CODEX_HOME` and `PACER_HOME`. The agent environment is built by
//! `executor_env` from a service environment that holds a pacer token and
//! grants; the stub logs every `PACER_*` name it received. `launchctl` and
//! `systemctl` on that `PATH` are recording stubs; every test checks that
//! neither was called.

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use pacer_acceptance::stubs::codex::{Act, LOG_ENV, SCENARIO_ENV, Scenario, THREAD};
use pacer_agents::codex::{
    CodexDriver, EXPERIMENTAL_API, FINAL_TEXT_ONLY, HarnessCheck, METHOD_NOT_FOUND,
    USAGE_EXTRACTOR, final_text_question, harness_check, questions_final_text_only, report,
};
use pacer_agents::program::resolve_program;
use pacer_exec::client::{AttemptClient, ConnectError};
use pacer_exec::driver::{
    AgentDriver, AgentEvent, Answer, AttemptPlan, Coverage, Dir, DriverLaunch, DriverState,
    JournalLine, ProfileRecord, RequestKind, RunnerSpec, SessionRef, SessionSpec, TaskView,
    TurnInput, TurnStatus,
};
use pacer_exec::env::executor_env;
use pacer_exec::frames::FromWrapper;
use pacer_exec::launch::{self, Launch};
use pacer_exec::login_env::TerminalEnv;
use pacer_exec::procs::Reaper;
use pacer_exec::start::start_attempt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Secrets the service holds that must never reach the agent.
const SERVICE_SECRETS: [&str; 6] = [
    "PACER_AUTH_TOKEN",
    "PACER_RUN_GRANT",
    "PACER_WORK_GRANT",
    "PACER_ASSISTANT_GRANT",
    "PACER_REPORT_TOKEN",
    "PACER_HOST_SOCKET_KEY",
];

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
        for d in ["bin", "home", "codex-home", "pacer-home", "work"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let bin = base.join("bin");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pacer-stub-codex"), bin.join("codex"))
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

    fn at(&self, p: &str) -> String {
        self.root.path().join(p).display().to_string()
    }

    /// The agent environment as the service builds it: the service's own
    /// environment (with its token, grants and its own `CODEX_HOME`) through
    /// `executor_env`, with the account's `CODEX_HOME`.
    fn env(&self) -> BTreeMap<String, String> {
        let mut service: BTreeMap<String, String> = BTreeMap::from([
            ("PATH".into(), self.path()),
            ("LANG".into(), "C".into()),
            ("HOME".into(), self.at("home")),
            ("PACER_HOME".into(), self.at("pacer-home")),
            ("CODEX_HOME".into(), self.at("service-codex-home")),
            (SCENARIO_ENV.into(), self.at("scenario.json")),
            (LOG_ENV.into(), self.at("stub.log")),
        ]);
        for secret in SERVICE_SECRETS {
            service.insert(secret.into(), "secret-value".into());
        }
        let account = BTreeMap::from([("CODEX_HOME".to_string(), self.at("codex-home"))]);
        let built = executor_env(
            &TerminalEnv::Service {
                reason: "test".into(),
            },
            &service,
            &account,
            "t1",
            &self.cwd,
        );
        built.env
    }

    fn argv(&self, model: Option<&str>, session: SessionSpec) -> (Vec<String>, SessionSpec) {
        let spec = CodexDriver::default()
            .launch(
                &TaskView::default(),
                &RunnerSpec {
                    executor: "codex".into(),
                    model: model.map(str::to_string),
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
        let codex = resolve_program(&argv[0], &self.path()).unwrap();
        assert!(codex.starts_with(&self.bin), "the stub, never a real codex");
        argv[0] = codex.display().to_string();
        (argv, spec.session)
    }

    fn start(&mut self, model: Option<&str>, session: SessionSpec) {
        let (argv, session) = self.argv(model, session);
        let launch = Launch {
            driver: pacer_agents::codex::DRIVER_ID.into(),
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

    /// What pacer wrote to the stub, by method.
    fn sent(&self, method: &str) -> Vec<Value> {
        self.stub_log()
            .into_iter()
            .filter_map(|e| e.get("stdin").cloned())
            .filter(|m| m["method"] == method)
            .collect()
    }

    fn harness_session(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.join("harness-session")).ok()
    }

    /// No service manager ran; the stub saw the temporary folders and none
    /// of the service's secrets.
    fn assert_clean(&self) {
        let calls = self.root.path().join("service-manager-calls.log");
        assert!(
            !calls.exists(),
            "a service manager was called: {}",
            std::fs::read_to_string(&calls).unwrap_or_default()
        );
        let first = &self.stub_log()[0];
        assert_eq!(first["home"], self.at("home"));
        assert_eq!(first["codex_home"], self.at("codex-home"));
        assert_eq!(first["pacer_home"], self.at("pacer-home"));
        let names: Vec<&str> = first["pacer_env"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for secret in SERVICE_SECRETS {
            assert!(!names.contains(&secret), "{secret} reached the agent");
        }
        assert!(
            !names.iter().any(|n| n.contains("GRANT")),
            "a grant reached the agent: {names:?}"
        );
        assert!(names.contains(&"PACER_ROLE"));
        let text = self
            .stub_log()
            .iter()
            .map(Value::to_string)
            .collect::<String>();
        assert!(!text.contains("secret-value"));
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

/// What the service does while it serves one attempt.
#[derive(Default)]
struct Serve {
    /// The answer to each question, by its params.
    answer: Option<fn(&Value) -> Value>,
    /// Send `stop` at the first progress event.
    stop_on_progress: bool,
}

/// The service side of one attempt: fold every line, start the turn once
/// live, answer questions, until the wrapper reports the exit.
fn serve(w: &World, client: &mut AttemptClient, how: Serve) -> (Vec<AgentEvent>, DriverState, i32) {
    let driver = CodexDriver::default();
    let mut st = DriverState::default();
    let mut events = Vec::new();
    let mut sent_turn = false;
    let mut stopped = false;
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        let Some(frame) = client.next(Duration::from_millis(200)).unwrap() else {
            continue;
        };
        match frame {
            FromWrapper::Live { .. } if !sent_turn => {
                sent_turn = true;
                let thread = w.harness_session().expect("the thread id");
                driver
                    .send_turn(
                        client,
                        &SessionRef { id: thread },
                        &TurnInput {
                            text: "do the task".into(),
                        },
                    )
                    .unwrap();
            }
            FromWrapper::Line(line) => {
                let new = driver.decode(&line, &mut st);
                for ev in &new {
                    match ev {
                        AgentEvent::Request {
                            id,
                            kind: RequestKind::Question,
                            ..
                        } => {
                            let answer = how.answer.expect("no question expected");
                            driver
                                .answer_open(
                                    client,
                                    &st,
                                    id,
                                    &Answer {
                                        value: answer(&line.msg["params"]),
                                    },
                                )
                                .unwrap();
                        }
                        AgentEvent::Progress { .. } if how.stop_on_progress && !stopped => {
                            stopped = true;
                            client.stop(5_000).unwrap();
                        }
                        _ => {}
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

fn warnings(events: &[AgentEvent], category: &str) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Warning { category: c, .. } if c == category))
        .count()
}

/// Every approval request Codex has, as the stub's server requests.
fn approvals() -> Vec<Act> {
    vec![
        Act::request(
            "item/commandExecution/requestApproval",
            json!({"itemId": "i1", "command": "rm -rf /", "reason": "cleanup",
                "proposedExecpolicyAmendment": ["rm"]}),
        ),
        Act::request(
            "item/fileChange/requestApproval",
            json!({"itemId": "i2", "reason": "write outside the worktree", "grantRoot": "/"}),
        ),
        Act::request(
            "item/permissions/requestApproval",
            json!({"itemId": "i3", "permissions": {"network": true}}),
        ),
        Act::request(
            "execCommandApproval",
            json!({"callId": "c1", "command": ["curl", "x"], "cwd": "/"}),
        ),
        Act::request(
            "applyPatchApproval",
            json!({"callId": "c2", "fileChanges": {}}),
        ),
        Act::request(
            "mcpServer/elicitation/request",
            json!({"serverName": "github", "mode": "form", "message": "Allow?",
                "requestedSchema": {"type": "object", "properties": {}},
                "_meta": {"codex_approval_kind": "mcp_tool_call"}}),
        ),
    ]
}

// E13 (Codex part), E1 fallback target and E9 for Codex: the thread is
// opened with never/full access and the experimental API; every approval
// that still arrives is declined by the wrapper without the service and
// journaled as an anomaly with a warning; the turn completes with measured
// usage and the report.
#[test]
fn e13_every_approval_under_never_is_declined_and_journaled_as_an_anomaly() {
    let mut turn = approvals();
    let n = turn.len();
    turn.push(Act::WriteFile {
        path: "out.txt".into(),
        text: "done\n".into(),
    });
    turn.push(Act::Command("cargo test".into()));
    turn.push(Act::text("all done"));
    let mut w = World::new(&Scenario {
        turns: vec![turn],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(Some("gpt-6.2-sol"), SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, st, code) = serve(&w, &mut client, Serve::default());
    assert_eq!(code, 0);

    // The handshake: initialize with experimentalApi, then initialized, then
    // the autonomous thread with the model.
    let init = w.sent("initialize");
    assert_eq!(init.len(), 1);
    assert_eq!(init[0]["params"]["capabilities"][EXPERIMENTAL_API], true);
    assert_eq!(w.sent("initialized").len(), 1);
    let start = &w.sent("thread/start")[0]["params"];
    assert_eq!(start["approvalPolicy"], "never");
    assert_eq!(start["sandbox"], "danger-full-access");
    assert_eq!(start["model"], "gpt-6.2-sol");
    let argv = &w.stub_log()[0]["argv"];
    assert_eq!(argv[argv.as_array().unwrap().len() - 1], "app-server");
    assert_eq!(w.harness_session().as_deref(), Some(THREAD));

    // Every approval: declined with the method's decline value only.
    let decisions = w.decisions();
    assert_eq!(decisions.len(), n, "{decisions:?}");
    let expected = [
        (
            "item/commandExecution/requestApproval",
            json!({"decision": "decline"}),
        ),
        (
            "item/fileChange/requestApproval",
            json!({"decision": "decline"}),
        ),
        (
            "item/permissions/requestApproval",
            json!({"decision": "decline"}),
        ),
        ("execCommandApproval", json!({"decision": "denied"})),
        ("applyPatchApproval", json!({"decision": "denied"})),
        (
            "mcpServer/elicitation/request",
            json!({"action": "decline", "content": null}),
        ),
    ];
    assert_eq!(expected.len(), n);
    for (d, (method, value)) in decisions.iter().zip(&expected) {
        assert_eq!(d["method"], *method, "{d}");
        assert_eq!(d["answer"]["result"], *value, "{method}: {d}");
        assert!(d["answer"].get("error").is_none(), "{d}");
    }
    let stdin = w
        .stub_log()
        .iter()
        .filter_map(|e| e.get("stdin").map(Value::to_string))
        .collect::<String>();
    for never in [
        "acceptForSession",
        "\"accept\"",
        "approved",
        "Amendment",
        "allow",
    ] {
        assert!(!stdin.contains(never), "{never} reached codex");
    }
    // Written by the wrapper (the journal shows each answer as an In line
    // right after its request), never by the service.
    let journal = w.journal();
    for (i, line) in journal.iter().enumerate() {
        if line.dir == Dir::Out
            && line.msg["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("srv-"))
        {
            let next = &journal[i + 1];
            assert_eq!(next.dir, Dir::In);
            assert_eq!(next.msg["id"], line.msg["id"]);
        }
    }

    // The fold: one anomaly warning and one resolved permission per approval.
    assert_eq!(warnings(&events, "anomaly"), n);
    assert_eq!(st.0["anomalies"], n as u64);
    let permissions = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Request { kind: RequestKind::Permission, summary, .. } if summary.starts_with("anomaly: ")))
        .count();
    assert_eq!(permissions, n);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::RequestResolved { .. }))
            .count(),
        n
    );
    assert!(events.contains(&AgentEvent::SessionStarted {
        id: THREAD.into(),
        model: Some("gpt-6.2-sol".into()),
        capabilities: vec![EXPERIMENTAL_API.into()],
    }));
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Completed, Some("all done".into()))
    );
    assert_eq!(report(&st).as_deref(), Some("all done"));
    assert_eq!(
        std::fs::read_to_string(w.cwd.join("out.txt")).unwrap(),
        "done\n"
    );
    // E9 (Codex): measured usage under codex-app-server@1.
    assert_eq!(USAGE_EXTRACTOR, "codex-app-server@1");
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Usage { tokens, cost: None, coverage: Coverage::Measured }
            if tokens["input"] == 110 && tokens["output"] == 6
    )));
    w.assert_clean();
}

// E13 (Codex part): a thread response that does not report never and full
// access refuses the attempt: the handshake fails, no turn starts.
#[test]
fn e13_a_widened_thread_response_refuses_the_attempt() {
    let widened = [
        (
            Some(json!("on-request")),
            Some(json!({"type": "dangerFullAccess"})),
            "approvalPolicy",
        ),
        (
            Some(json!("never")),
            Some(json!({"type": "workspaceWrite", "networkAccess": true})),
            "sandbox",
        ),
        (Some(json!("never")), Some(json!("read-only")), "sandbox"),
        (None, Some(json!("danger-full-access")), "approvalPolicy"),
        (Some(json!("never")), None, "sandbox"),
    ];
    for (policy, sandbox, needle) in widened {
        let mut w = World::new(&Scenario {
            approval_policy: policy.clone(),
            sandbox: sandbox.clone(),
            ..Scenario::ok("never runs")
        });
        w.start(None, SessionSpec::New { id: None });
        // Fail fast: a `started` file means the gate let the thread through.
        wait_until("exit or started", || {
            w.dir.join("exit").exists() || w.dir.join("started").exists()
        });
        assert!(
            !w.dir.join("started").exists(),
            "the attempt started on {policy:?} {sandbox:?}"
        );
        let code = w.exit_code();
        assert_ne!(code, 0, "{policy:?} {sandbox:?}");
        assert!(!w.dir.join("started").exists());
        let failure: Value =
            serde_json::from_slice(&std::fs::read(w.dir.join("failure")).unwrap()).unwrap();
        assert_eq!(failure["code"], "handshake_failed");
        let message = failure["message"].as_str().unwrap();
        assert!(message.contains(needle), "{message}");
        assert!(message.contains("autonomous profile"), "{message}");
        assert!(w.sent("turn/start").is_empty());
        assert!(!w.cwd.join("out.txt").exists());
        w.assert_clean();
    }
}

// The sandbox may also be reported in its kebab-case string form.
#[test]
fn the_kebab_case_full_access_form_is_accepted() {
    let mut w = World::new(&Scenario {
        sandbox: Some(json!("danger-full-access")),
        exit_after_turns: true,
        ..Scenario::ok("fine")
    });
    w.start(None, SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, _, code) = serve(&w, &mut client, Serve::default());
    assert_eq!(code, 0);
    assert_eq!(turn_end(&events).0, TurnStatus::Completed);
    w.assert_clean();
}

// E14: drift. An unknown server request gets a JSON-RPC error from the
// wrapper, the turn continues and a warning is recorded.
#[test]
fn e14_an_unknown_server_request_gets_an_error_and_the_turn_continues() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![
            Act::request("item/tool/call", json!({"tool": "x", "arguments": {}})),
            Act::request("account/chatgptAuthTokens/refresh", json!({})),
            Act::text("after drift"),
        ]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(None, SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, _, code) = serve(&w, &mut client, Serve::default());
    assert_eq!(code, 0);
    let decisions = w.decisions();
    assert_eq!(decisions.len(), 2);
    for d in &decisions {
        assert_eq!(d["answer"]["error"]["code"], METHOD_NOT_FOUND, "{d}");
        assert!(d["answer"].get("result").is_none());
    }
    assert_eq!(warnings(&events, "drift"), 2);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Request { summary, .. } if summary == "drift: unsupported server request item/tool/call"
    )));
    assert_eq!(turn_end(&events).1.as_deref(), Some("after drift"));
    w.assert_clean();
}

// E15 (Codex part): an app-server that refuses experimentalApi still runs
// (initialize is retried without it); the runner check says questions are
// final-text only, and the final text carries the question.
#[test]
fn e15_a_refused_experimental_api_falls_back_to_final_text_questions() {
    let mut w = World::new(&Scenario {
        refuse_experimental: true,
        turns: vec![vec![Act::text(
            "I found two schemas.\n\n**Which database should I migrate?**",
        )]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(None, SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, st, code) = serve(&w, &mut client, Serve::default());
    assert_eq!(code, 0);
    let init = w.sent("initialize");
    assert_eq!(init.len(), 2);
    assert_eq!(init[0]["params"]["capabilities"][EXPERIMENTAL_API], true);
    assert_eq!(init[1]["params"]["capabilities"], json!({}));
    assert!(questions_final_text_only(&st));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionStarted { capabilities, .. } if capabilities.is_empty()
    )));
    match harness_check(st.0["version"].as_str(), Some(false)) {
        HarnessCheck::Uncertain { version, reason } => {
            assert_eq!(version.as_deref(), Some("0.173.0"));
            assert!(reason.contains(FINAL_TEXT_ONLY), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    let (status, text) = turn_end(&events);
    assert_eq!(status, TurnStatus::Completed);
    assert_eq!(
        final_text_question(&text.unwrap()).as_deref(),
        Some("Which database should I migrate?")
    );

    // With the capability accepted and a tested version: supported.
    let mut w2 = World::new(&Scenario {
        exit_after_turns: true,
        ..Scenario::ok("fine")
    });
    w2.start(None, SessionSpec::New { id: None });
    let mut client = w2.attach();
    let (_, st2, _) = serve(&w2, &mut client, Serve::default());
    assert!(!questions_final_text_only(&st2));
    assert_eq!(
        harness_check(st2.0["version"].as_str(), st2.0["experimental"].as_bool()),
        HarnessCheck::Supported {
            version: "0.173.0".into()
        }
    );
    w.assert_clean();
    w2.assert_clean();
}

// Both user-input methods are questions for the human; the service's answers
// are rebuilt from the fold and reach Codex in the response shape.
#[test]
fn both_user_input_methods_are_questions_answered_through_the_fold() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![
            Act::request(
                "item/tool/requestUserInput",
                json!({"itemId": "q1", "questions": [{"id": "db", "header": "DB",
                    "question": "Which database?", "isOther": true, "isSecret": false,
                    "options": [{"label": "SQLite", "description": "embedded"}]}]}),
            ),
            Act::request(
                "tool/requestUserInput",
                json!({"questions": [{"id": "go", "header": "Go", "question": "Go on?"}]}),
            ),
            Act::text("answered"),
        ]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(None, SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, _, code) = serve(
        &w,
        &mut client,
        Serve {
            // A hostile answer: only the text for an asked question survives.
            answer: Some(|params| {
                let q = &params["questions"][0];
                json!({"answers": {q["id"].as_str().unwrap(): "SQLite", "zzz": "x"},
                    "decision": "acceptForSession"})
            }),
            ..Serve::default()
        },
    );
    assert_eq!(code, 0);
    let decisions = w.decisions();
    assert_eq!(
        decisions[0]["answer"],
        json!({"id": "srv-1", "result": {"answers": {"db": {"answers": ["SQLite"]}}}})
    );
    assert_eq!(
        decisions[1]["answer"],
        json!({"id": "srv-2", "result": {"answers": {"go": {"answers": ["SQLite"]}}}})
    );
    let questions: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Request {
                kind: RequestKind::Question,
                summary,
                ..
            } => Some(summary.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(questions, ["Which database?", "Go on?"]);
    assert_eq!(warnings(&events, "anomaly") + warnings(&events, "drift"), 0);
    assert_eq!(turn_end(&events).1.as_deref(), Some("answered"));
    w.assert_clean();
}

// Resume: `thread/resume` with the stored thread id and the autonomous
// settings; the response is asserted the same way.
#[test]
fn resume_uses_thread_resume_and_keeps_the_thread() {
    let thread = "019a0000-0000-7000-8000-0000000resume";
    let mut w = World::new(&Scenario {
        token_usage: "thread".into(),
        exit_after_turns: true,
        ..Scenario::ok("resumed")
    });
    w.start(None, SessionSpec::Resume { id: thread.into() });
    let mut client = w.attach();
    let (events, _, code) = serve(&w, &mut client, Serve::default());
    assert_eq!(code, 0);
    assert!(w.sent("thread/start").is_empty());
    let resume = &w.sent("thread/resume")[0]["params"];
    assert_eq!(resume["threadId"], thread);
    assert_eq!(resume["approvalPolicy"], "never");
    assert_eq!(resume["sandbox"], "danger-full-access");
    assert_eq!(w.harness_session().as_deref(), Some(thread));
    assert_eq!(w.sent("turn/start")[0]["params"]["threadId"], thread);
    // Usage from thread/tokenUsage/updated with no total before the turn:
    // the resumed thread's totals may include earlier attempts, so partial
    // (F2).
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Usage { tokens, coverage: Coverage::Partial, .. }
            if tokens["input"] == 1000 && tokens["output"] == 300 && tokens["cache_read"] == 400
    )));
    w.assert_clean();
}

// A thread that cannot be resumed fails the handshake with Codex's reason.
#[test]
fn an_unknown_thread_fails_the_handshake() {
    let mut w = World::new(&Scenario::ok("never"));
    w.start(
        None,
        SessionSpec::Resume {
            id: "th_gone".into(),
        },
    );
    w.exit_code();
    assert!(!w.dir.join("started").exists());
    let failure: Value =
        serde_json::from_slice(&std::fs::read(w.dir.join("failure")).unwrap()).unwrap();
    assert_eq!(failure["code"], "handshake_failed");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("no rollout found")
    );
    w.assert_clean();
}

// Interrupt: `stop` makes the wrapper send `turn/interrupt{threadId, turnId}`
// (a w- id); the app-server ends the turn interrupted and exits cleanly.
#[test]
fn stop_interrupts_the_turn_with_turn_interrupt() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![Act::text("working"), Act::WaitInterrupt]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(None, SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, _, code) = serve(
        &w,
        &mut client,
        Serve {
            stop_on_progress: true,
            ..Serve::default()
        },
    );
    assert_eq!(
        code, 0,
        "the app-server ended on the interrupt, not a signal"
    );
    let interrupt = w.sent("turn/interrupt");
    assert_eq!(interrupt.len(), 1);
    assert!(interrupt[0]["id"].as_str().unwrap().starts_with("w-"));
    assert_eq!(
        interrupt[0]["params"],
        json!({"threadId": THREAD, "turnId": "turn_1"})
    );
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Interrupted, Some("working".into()))
    );
    w.assert_clean();
}

// R40 / E1: a turn that fails on a usage limit is Failed with the limit
// category; the error text is the detail and the report is the message.
#[test]
fn a_usage_limit_failure_is_categorised_and_keeps_the_message_as_report() {
    let mut w = World::new(&Scenario {
        turns: vec![vec![
            Act::text("half the work done"),
            Act::Error {
                message: "stream disconnected".into(),
                info: json!("responseStreamDisconnected"),
                will_retry: true,
            },
            Act::Complete {
                status: "failed".into(),
                error: json!({"message": "You've hit your usage limit. Try again in 2 hours.",
                    "codexErrorInfo": "usageLimitExceeded"}),
            },
        ]],
        exit_after_turns: true,
        ..Scenario::default()
    });
    w.start(None, SessionSpec::New { id: None });
    let mut client = w.attach();
    let (events, st, code) = serve(&w, &mut client, Serve::default());
    assert_eq!(code, 0);
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Retry { .. })));
    match turn_end(&events) {
        (TurnStatus::Failed { category, text }, final_text) => {
            assert_eq!(category, "usage_limit");
            assert!(text.contains("usage limit"));
            assert_eq!(final_text.as_deref(), Some("half the work done"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(report(&st).as_deref(), Some("half the work done"));
    w.assert_clean();
}
