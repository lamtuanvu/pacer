#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.11 scenarios W1-W7 and the review part of D13, with the core off: answering an open
//! question of a live attempt (also across a service restart), a resumed turn on the harness
//! session (`send_back`), review verdicts with their activity entry, wait, dismiss and
//! request-review, over HTTP and stdio. Stub agents are first on `PATH`; `launchctl` and
//! `systemctl` are recording stubs; `HOME` and `PACER_HOME` are temporary.
use pacer_acceptance::stubs::acp;
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const CLAUDE: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), CLAUDE).unwrap();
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

/// The claude stub for protocol sessions; every start appends a line to the returned file.
fn claude(sb: &Sandbox, scenario: &Scenario) -> PathBuf {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    let starts = sb.scratch("claude-starts").join("starts.log");
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\nif [ -n \"$PACER_CANARY_MARKER\" ]; then exec '{2}' \"$@\"; fi\ncase \"$*\" in\n  *--version*) exec '{2}' \"$@\" ;;\n  *stream-json*) echo \"start $*\" >> '{0}'; PACER_STUB_CLAUDE_SCENARIO='{1}' exec '{2}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            starts.display(),
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
    starts
}

fn starts(file: &PathBuf) -> Vec<String> {
    fs::read_to_string(file)
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn ask(question: &str) -> Vec<Act> {
    vec![
        Act::tool(
            "AskUserQuestion",
            json!({"questions": [{"question": question}]}),
        ),
        Act::text("going on"),
        Act::ok("finished after the answer"),
    ]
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

fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn settled(sb: &Sandbox, id: &str) -> Value {
    let done = |t: &Value| {
        matches!(
            t["state"].as_str(),
            Some("done" | "partial" | "failed" | "limit" | "stopped")
        ) && t["run"].is_null()
    };
    assert!(
        sb.wait_until(WAIT, || done(&stored(sb, id))),
        "never settled: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
}

fn asked(sb: &Sandbox, id: &str) -> Value {
    let open = |t: &Value| t["question"].is_object() && t["question"]["answer"].is_null();
    assert!(
        sb.wait_until(WAIT, || open(&stored(sb, id))),
        "no question: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
}

/// The tail of every service log of the sandbox, for a failure message.
fn service_logs(sb: &Sandbox) -> String {
    let root = sb.home().parent().map(PathBuf::from).unwrap_or_default();
    let mut out = String::new();
    for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("stderr-serve") {
            let text = fs::read_to_string(entry.path()).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(25).collect();
            out += &format!(
                "--- {name}\n{}\n",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            );
        }
    }
    out
}

fn run_dir(sb: &Sandbox, id: &str, attempt: u32) -> PathBuf {
    sb.pacer_home()
        .join("runs")
        .join(id)
        .join(attempt.to_string())
}

fn journal(sb: &Sandbox, id: &str, attempt: u32) -> String {
    fs::read_to_string(run_dir(sb, id, attempt).join("protocol.jsonl")).unwrap_or_default()
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn code(reply: &Value) -> String {
    reply["error"]["data"]["code"]
        .as_str()
        .or_else(|| reply["error"]["code"].as_str())
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned()
}

fn http_json(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    sb.http(service, op, params).json()
}

#[test]
fn w1_a_live_answer_reaches_the_asking_agent_over_http() {
    let sb = setup();
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![ask("Which database?")],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "pick a database");
    let before = asked(&sb, &id);
    assert_eq!(before["state"], "running", "{before}");
    let rev = before["rev"].as_i64().unwrap();
    // A stale revision is refused and answers nothing.
    let stale = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "SQLite", "expect_rev": rev + 50}),
    );
    assert_eq!(code(&stale), "conflict", "{stale}");
    assert!(stored(&sb, &id)["question"]["answer"].is_null());
    let reply = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "SQLite"}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    assert_eq!(reply["result"]["task"]["task_id"], json!(id), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1, "{task}");
    assert!(task["question"].is_null(), "{task}");
    assert!(
        journal(&sb, &id, 1).contains("SQLite"),
        "the agent never saw it"
    );
    assert_eq!(starts(&log).len(), 1, "a second agent started");
    // The question is closed: a second answer finds nothing to answer.
    let late = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "again"}),
    );
    assert!(late.get("error").is_some(), "{late}");
    drop(service);
    quiet(&sb);
}

#[test]
fn w1_a_live_answer_reaches_the_asking_agent_over_stdio() {
    let sb = setup();
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![ask("Which cache?")],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "pick a cache");
    asked(&sb, &id);
    // The service's tracker holds the attempt; the stdio door only posts the answer.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("task.answer", json!({"id": id, "text": "redis"}));
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    assert!(journal(&sb, &id, 1).contains("redis"));
    assert_eq!(starts(&log).len(), 1);
    drop(rpc);
    drop(service);
    quiet(&sb);
}

#[test]
fn v9_an_answer_after_a_service_restart_is_delivered_by_the_reattached_tracker() {
    let sb = setup();
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![ask("Which queue?")],
            ..Scenario::default()
        },
    );
    let mut service = sb.serve();
    let id = delegate(&sb, &service, "pick a queue");
    asked(&sb, &id);
    assert!(service.kill_hard(Duration::from_secs(10)).is_some());
    drop(service);
    // The service is gone; the wrapper and the agent are not, and the question is still open.
    let service = sb.serve();
    let reply = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "nats"}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1, "{task}");
    assert!(journal(&sb, &id, 1).contains("nats"));
    assert_eq!(starts(&log).len(), 1, "a second agent started");
    drop(service);
    quiet(&sb);
}

fn plain() -> Scenario {
    Scenario {
        turns: vec![
            vec![Act::text("first"), Act::ok("first result")],
            vec![Act::text("second"), Act::ok("second result")],
        ],
        ..Scenario::default()
    }
}

#[test]
fn w3_send_back_resumes_the_same_task_on_its_harness_session() {
    let sb = setup();
    let log = claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let first = settled(&sb, &id);
    assert_eq!(first["state"], "done", "{first}");
    let session = first["harnessSession"].as_str().unwrap().to_owned();
    let reply = http_json(
        &sb,
        &service,
        "task.review",
        json!({"id": id, "verdict": "send_back", "note": "fix the typo",
            "expect_rev": first["rev"]}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    assert_eq!(reply["result"]["retry"]["id"], json!(id), "{reply}");
    assert!(
        sb.wait_until(WAIT, || stored(&sb, &id)["attempts"]
            .as_array()
            .is_some_and(|a| a.len() == 2)
            && stored(&sb, &id)["run"].is_null()),
        "{}",
        stored(&sb, &id)
    );
    let second = stored(&sb, &id);
    assert_eq!(second["state"], "done", "{second}");
    assert_eq!(second["harnessSession"], json!(session), "{second}");
    let launches = starts(&log);
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert!(launches[1].contains(&session), "not resumed: {launches:?}");
    assert!(
        journal(&sb, &id, 2).contains("Review feedback: fix the typo"),
        "{}",
        journal(&sb, &id, 2)
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn w4_accept_and_reject_record_the_verdict_and_its_activity() {
    let sb = setup();
    claude(&sb, &plain());
    let service = sb.serve();
    let (a, b) = (
        delegate(&sb, &service, "first note"),
        delegate(&sb, &service, "second note"),
    );
    let (ta, tb) = (settled(&sb, &a), settled(&sb, &b));
    let ok = http_json(
        &sb,
        &service,
        "task.review",
        json!({"id": a, "verdict": "accept", "kind": "docs", "note": "good",
            "expect_rev": ta["rev"], "expect_state": "done"}),
    );
    assert!(ok.get("error").is_none(), "{ok}");
    assert_eq!(ok["result"]["task"]["review"]["accepted"], true, "{ok}");
    let rejected = http_json(
        &sb,
        &service,
        "task.review",
        json!({"id": b, "verdict": "reject", "expect_rev": tb["rev"]}),
    );
    assert_eq!(
        rejected["result"]["task"]["review"]["accepted"], false,
        "{rejected}"
    );
    // A second verdict on a stale revision is a conflict that carries the task.
    let stale = http_json(
        &sb,
        &service,
        "task.review",
        json!({"id": a, "verdict": "reject", "expect_rev": ta["rev"]}),
    );
    assert_eq!(code(&stale), "conflict", "{stale}");
    let activity = http_json(
        &sb,
        &service,
        "activity.list",
        json!({"kinds": ["verdict"]}),
    );
    let texts = activity["result"]["entries"]
        .as_array()
        .map(|e| {
            e.iter()
                .map(|e| e["text"].as_str().unwrap_or("").to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        texts.iter().any(|t| t.starts_with("Accepted")),
        "{activity}"
    );
    assert!(
        texts.iter().any(|t| t.starts_with("Rejected")),
        "{activity}"
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn w4_the_request_is_checked_before_anything_is_recorded() {
    let sb = setup();
    claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &id);
    for (params, message) in [
        (json!({"id": id}), "give a verdict or accepted"),
        (
            json!({"id": id, "verdict": "send_back"}),
            "send_back requires a note",
        ),
        (
            json!({"id": id, "verdict": "retry"}),
            "retry requires an executor",
        ),
        (
            json!({"id": id, "verdict": "accept", "kind": "nope"}),
            "unknown kind \"nope\"",
        ),
    ] {
        let reply = http_json(&sb, &service, "task.review", params.clone());
        assert_eq!(code(&reply), "invalid_input", "{params}: {reply}");
        assert_eq!(reply["error"]["message"], message, "{reply}");
    }
    let wrong = http_json(
        &sb,
        &service,
        "task.review",
        json!({"id": id, "verdict": "accept", "expect_state": "failed"}),
    );
    assert_eq!(code(&wrong), "conflict", "{wrong}");
    assert!(stored(&sb, &id)["review"].is_null());
    assert_eq!(stored(&sb, &id)["rev"], t["rev"]);
    let missing = http_json(
        &sb,
        &service,
        "task.review",
        json!({"id": "t-20261211-000000-ffff", "verdict": "accept"}),
    );
    assert_eq!(code(&missing), "unknown_task", "{missing}");
    drop(service);
    quiet(&sb);
}

#[test]
fn w6_wait_returns_on_settle_and_at_the_deadline() {
    let sb = setup();
    claude(
        &sb,
        &Scenario {
            turns: vec![vec![
                Act::Sleep(4000),
                Act::text("slow"),
                Act::ok("slow done"),
            ]],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "slow note");
    let started = std::time::Instant::now();
    let early = http_json(
        &sb,
        &service,
        "task.wait",
        json!({"id": id, "timeout_s": 1}),
    );
    assert!(started.elapsed() < Duration::from_secs(3), "{early}");
    assert!(
        matches!(
            early["result"]["state"].as_str(),
            Some("queued" | "running")
        ),
        "{early}"
    );
    let done = http_json(
        &sb,
        &service,
        "task.wait",
        json!({"id": id, "timeout_s": 60}),
    );
    assert_eq!(done["result"]["state"], "done", "{done}");
    let missing = http_json(
        &sb,
        &service,
        "task.wait",
        json!({"id": "t-20261211-000000-ffff", "timeout_s": 1}),
    );
    assert_eq!(code(&missing), "unknown_task", "{missing}");
    // The same wait over stdio.
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("task.wait", json!({"id": id, "timeout_s": 5}));
    assert_eq!(reply["result"]["state"], "done", "{reply}");
    drop(rpc);
    drop(service);
    quiet(&sb);
}

#[test]
fn w7_request_review_and_dismiss_are_native() {
    let sb = setup();
    claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &id);
    let requested = http_json(
        &sb,
        &service,
        "task.request_review",
        json!({"id": id, "note": "please look", "expect_rev": t["rev"]}),
    );
    assert!(requested.get("error").is_none(), "{requested}");
    assert_eq!(stored(&sb, &id)["reviewRequest"]["note"], "please look");
    let dismissed = http_json(&sb, &service, "task.dismiss", json!({"ids": [id]}));
    assert_eq!(dismissed["result"]["dismissed"], json!([id]), "{dismissed}");
    assert!(
        !stored(&sb, &id)["dismissed"].is_null(),
        "{}",
        stored(&sb, &id)
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn a_generic_write_cannot_requeue_a_settled_task() {
    let sb = setup();
    claude(&sb, &plain());
    let service = sb.serve();
    let id = delegate(&sb, &service, "write a note");
    let t = settled(&sb, &id);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let result = store.update(&id, t["rev"].as_i64().unwrap(), 1.0, |task| {
        task["state"] = json!("queued");
    });
    assert!(
        result.is_err(),
        "a settled task was requeued by a plain write"
    );
    assert_eq!(stored(&sb, &id)["state"], "done");
    drop(service);
    quiet(&sb);
}

#[test]
fn v10_a_wrapper_lost_with_an_open_question_settles_and_a_late_answer_is_refused() {
    let sb = setup();
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![ask("Which engine?")],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "pick an engine");
    let open = asked(&sb, &id);
    assert!(open["harnessSession"].is_string(), "{open}");
    let dir = run_dir(&sb, &id, 1);
    let wrapper: i32 = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(wrapper),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    let t = settled(&sb, &id);
    // The question died with the wrapper (R44): nothing is left waiting for an answer.
    assert!(t["question"].is_null(), "{t}");
    assert!(
        matches!(t["state"].as_str(), Some("failed" | "partial")),
        "{t}"
    );
    let late = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "too late"}),
    );
    assert_eq!(code(&late), "conflict", "{late}");
    assert_eq!(starts(&log).len(), 1, "an answer started another agent");
    drop(service);
    quiet(&sb);
}

#[test]
fn w1_an_answer_stays_on_the_question_it_answered_when_the_agent_asks_again() {
    let sb = setup();
    let turn = vec![
        Act::tool(
            "AskUserQuestion",
            json!({"questions": [{"question": "First question?"}]}),
        ),
        Act::tool(
            "AskUserQuestion",
            json!({"questions": [{"question": "Second question?"}]}),
        ),
        Act::text("going on"),
        Act::ok("finished after both answers"),
    ];
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![turn],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "ask twice");
    let first = asked(&sb, &id);
    assert!(
        first["question"]["text"]
            .as_str()
            .unwrap()
            .contains("First"),
        "{first}"
    );
    let reply = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "answer-one"}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    // The second question is open and unanswered; the first answer did not land on it.
    let second = {
        let open = |t: &Value| {
            t["question"]["text"]
                .as_str()
                .is_some_and(|q| q.contains("Second"))
        };
        assert!(
            sb.wait_until(WAIT, || open(&stored(&sb, &id))),
            "{}\n{}",
            stored(&sb, &id),
            service_logs(&sb)
        );
        stored(&sb, &id)
    };
    assert!(second["question"]["answer"].is_null(), "{second}");
    let reply = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "answer-two"}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    let seen = journal(&sb, &id, 1);
    assert!(seen.contains("answer-one") && seen.contains("answer-two"));
    assert_eq!(starts(&log).len(), 1, "a second agent started");
    drop(service);
    quiet(&sb);
}

/// Acceptance managed_dispatch m10: a stop on running managed work leaves `stopPending` and the
/// attempt's tracker settles it `stopped` (here, with the agent blocked on a question).
#[test]
fn m10_stop_on_running_managed_work_ends_in_stopped() {
    let sb = setup();
    let _log = claude(
        &sb,
        &Scenario {
            turns: vec![ask("Which port?")],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let submitted = http_json(
        &sb,
        &service,
        "dispatch.submit",
        json!({"goal": "pick a port", "repo": sb.repo().display().to_string(),
            "options": {}}),
    );
    let id = submitted["result"]["task_id"].as_str().unwrap().to_owned();
    asked(&sb, &id);
    let reply = http_json(&sb, &service, "dispatch.stop", json!({"id": id}));
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "stopped", "{task}");
    drop(service);
    quiet(&sb);
}

const GROK: &str = "planner: codex\naccounts:\n  grok: {kind: grok, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  grok: {}\nrouting:\n  - default: [grok]\n";

/// W5, ACP: an ACP agent that ends its turn on a question settles `needs_input`; the answer
/// resumes the harness session (`session/load`, not `session/new`) and the task finishes.
#[test]
fn w5_an_answer_resumes_an_acp_agent_on_its_session() {
    let sb = setup();
    fs::write(sb.pacer_home().join("strategy.yaml"), GROK).unwrap();
    let dir = sb.scratch("acp");
    let (first, second) = (dir.join("first.json"), dir.join("second.json"));
    let stub_log = dir.join("stub.log");
    let mine = |turn: Vec<acp::Act>| {
        acp::Scenario {
            agent_name: "grok".into(),
            turns: vec![turn],
            ..acp::Scenario::default()
        }
        .to_json()
        .to_string()
    };
    fs::write(
        &first,
        mine(vec![
            acp::Act::text("Which colour should the button be?"),
            acp::Act::end(),
        ]),
    )
    .unwrap();
    fs::write(
        &second,
        mine(vec![acp::Act::text("Made it blue."), acp::Act::end()]),
    )
    .unwrap();
    // Each launch is a new process that plays turn one of its scenario: the first launch asks,
    // the later ones finish.
    let seen = dir.join("launched");
    sb.stub_script(
        "grok",
        &format!(
            "#!/bin/bash\ncase \"$*\" in\n  *\"agent stdio\"*)\n    if [ -e '{seen}' ]; then S='{second}'; else S='{first}'; fi\n    touch '{seen}'\n    PACER_STUB_ACP_SCENARIO=\"$S\" PACER_STUB_LOG='{log}' exec -a grok '{stub}' \"$@\" ;;\n  --version) echo 'grok 1.0.0' ;;\n  --help) printf 'Commands:\\n  whoami   Show the account\\n' ;;\n  \"whoami --format json\") echo '{{\"isAuthenticated\":true,\"status\":\"authenticated\"}}' ;;\nesac\nexit 0\n",
            seen = seen.display(),
            first = first.display(),
            second = second.display(),
            log = stub_log.display(),
            stub = env!("CARGO_BIN_EXE_pacer-stub-acp")
        ),
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "make a button");
    let open = asked(&sb, &id);
    assert_eq!(open["state"], "needs_input", "{open}");
    let reply = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "blue", "expect_rev": open["rev"]}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}\n{}", service_logs(&sb));
    assert_eq!(task["attempts"].as_array().unwrap().len(), 2, "{task}");
    let log = fs::read_to_string(&stub_log).unwrap_or_default();
    assert!(log.contains("session/load"), "no session/load: {log}");
    assert_eq!(log.matches("session/new").count(), 1, "{log}");
    assert!(log.contains("blue"), "the prompt lacks the answer: {log}");
    drop(service);
    quiet(&sb);
}

/// W5, Codex: a `requestUserInput` server request is an open question of the live attempt; the
/// answer reaches the app server through the tracker's driver and the turn goes on.
#[test]
fn w5_a_live_answer_reaches_a_codex_app_server_request() {
    use pacer_acceptance::stubs::codex;
    let sb = setup();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        CLAUDE
            .replace("planner: codex", "planner: claude-code")
            .replace("claude-code: {}", "codex: {}")
            .replace("[claude-code]", "[codex]"),
    )
    .unwrap();
    let file = sb.scratch("codex-scenario").join("scenario.json");
    fs::write(
        &file,
        codex::Scenario {
            turns: vec![vec![
                codex::Act::request(
                    "item/tool/requestUserInput",
                    json!({"itemId": "q1", "questions": [{"id": "db", "header": "DB",
                        "question": "Which database?", "isOther": true, "isSecret": false,
                        "options": [{"label": "SQLite", "description": "embedded"}]}]}),
                ),
                codex::Act::text("answered"),
            ]],
            ..codex::Scenario::default()
        }
        .to_json()
        .to_string(),
    )
    .unwrap();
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
    let service = sb.serve();
    let id = delegate(&sb, &service, "pick a database");
    let open = asked(&sb, &id);
    let reply = http_json(
        &sb,
        &service,
        "task.answer",
        json!({"id": id, "text": "SQLite", "expect_rev": open["rev"]}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}\n{}", service_logs(&sb));
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1, "{task}");
    assert!(journal(&sb, &id, 1).contains("SQLite"));
    drop(service);
    quiet(&sb);
}

#[test]
fn d13_dispatch_answer_reaches_the_live_attempt_of_managed_work() {
    let sb = setup();
    let log = claude(
        &sb,
        &Scenario {
            turns: vec![ask("Which index?")],
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let submitted = http_json(
        &sb,
        &service,
        "dispatch.submit",
        json!({"goal": "pick an index", "repo": sb.repo().display().to_string(),
            "options": {}}),
    );
    let id = submitted["result"]["task_id"].as_str().unwrap().to_owned();
    let open = asked(&sb, &id);
    let reply = http_json(
        &sb,
        &service,
        "dispatch.answer",
        json!({"id": id, "text": "btree", "requestId": "ans-1",
            "expect_rev": open["rev"]}),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    assert!(journal(&sb, &id, 1).contains("btree"));
    assert_eq!(starts(&log).len(), 1, "an answer started another agent");
    // The same request again is a replay, not a second answer.
    let replay = http_json(
        &sb,
        &service,
        "dispatch.answer",
        json!({"id": id, "text": "btree", "requestId": "ans-1", "expect_rev": open["rev"]}),
    );
    assert!(replay.get("error").is_none(), "{replay}");
    drop(service);
    quiet(&sb);
}

/// Asks both questions at once, waits for the second one's answer and then long enough for the first's.
fn asks_two_at_once() -> Vec<Act> {
    let input = |q: &str| json!({"questions": [{"question": q}]});
    vec![
        Act::Emit(
            json!({"type": "control_request", "request_id": "first", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "tool_use_id": "tu-first",
            "input": input("First question?")}}),
        ),
        Act::Sleep(3000),
        Act::tool("AskUserQuestion", input("Second question?")),
        Act::Sleep(8000),
        Act::text("going on"),
        Act::ok("finished after both answers"),
    ]
}

fn shows(sb: &Sandbox, id: &str, words: &str) -> Value {
    let open = |t: &Value| {
        let q = &t["question"];
        q["answer"].is_null() && q["text"].as_str().is_some_and(|q| q.contains(words))
    };
    assert!(
        sb.wait_until(WAIT, || open(&stored(sb, id))),
        "{words}: {}\n{}",
        stored(sb, id),
        service_logs(sb)
    );
    stored(sb, id)
}

/// The request each answer went to: what pacer wrote to the agent.
fn given(sb: &Sandbox, id: &str, request: &str) -> String {
    let answers = journal(sb, id, 1);
    let to = |l: &&str| l.contains("control_response") && l.contains(request);
    answers
        .lines()
        .filter(to)
        .filter(|l| l.contains("answer-"))
        .collect()
}

/// Two questions are open at once. Each answer goes to the one the person saw, and the task then shows
/// the one that is left.
#[test]
fn w1_with_two_open_questions_each_answer_goes_to_the_one_the_task_showed() {
    let sb = setup();
    let turns = vec![asks_two_at_once()];
    claude(
        &sb,
        &Scenario {
            turns,
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "ask twice at once");
    let first = shows(&sb, &id, "First")["question"].clone();
    shows(&sb, &id, "Second");
    let answer = |text: &str| {
        let params = json!({"id": id, "text": text});
        let reply = http_json(&sb, &service, "task.answer", params);
        assert!(reply.get("error").is_none(), "{reply}");
    };
    // A person who still sees the first question answers that one, not the newest.
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let second = stored(&sb, &id)["question"].clone();
    let show = |t: &mut Value, q: &Value| {
        t["question"] = q.clone();
        Ok(())
    };
    store.update_current(&id, 1.0, |t| show(t, &first)).unwrap();
    answer("answer-one");
    assert!(sb.wait_until(WAIT, || given(&sb, &id, "\"first\"").contains("answer-one")));
    assert!(!given(&sb, &id, "\"req-1\"").contains("answer-one"));
    assert_eq!(shows(&sb, &id, "Second")["question"]["at"], second["at"]);
    answer("answer-two");
    assert!(given(&sb, &id, "\"req-1\"").contains("answer-two"));
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    drop(service);
    quiet(&sb);
}

/// An answer to a message goes to the open question the message asks, and to no other.
#[test]
fn w1_an_answer_message_goes_to_the_question_it_replies_to() {
    let sb = setup();
    let turns = vec![asks_two_at_once()];
    claude(
        &sb,
        &Scenario {
            turns,
            ..Scenario::default()
        },
    );
    let service = sb.serve();
    let id = delegate(&sb, &service, "ask twice at once");
    let first = shows(&sb, &id, "First")["question"]["text"].clone();
    shows(&sb, &id, "Second");
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let node = format!("task:{id}");
    let mut message = |body: &str| {
        let new = pacer_store::messages::NewMessage {
            task_id: Some(&id),
            root_id: &node,
            from: &node,
            to: "human",
            kind: "question",
            body,
            reply_to: None,
            request_id: None,
            held: false,
        };
        let sent = pacer_store::messages::insert(&mut store, &new, 1_000.0).unwrap();
        sent.0["id"].clone()
    };
    let other = message("Something else?");
    let asked = message(first.as_str().unwrap());
    for (to, text) in [(other, "answer-other"), (asked, "answer-first")] {
        let params = json!({"to": node, "body": text, "kind": "answer", "reply_to": to});
        let reply = http_json(&sb, &service, "msg.send", params);
        assert!(reply.get("error").is_none(), "{reply}");
    }
    assert!(sb.wait_until(WAIT, || {
        given(&sb, &id, "\"first\"").contains("answer-first")
    }));
    assert!(!given(&sb, &id, "\"req-1\"").contains("answer-"));
    assert!(!given(&sb, &id, "\"first\"").contains("answer-other"));
    let reply = http_json(&sb, &service, "task.stop", json!({"id": id}));
    assert!(reply.get("error").is_none(), "{reply}");
    settled(&sb, &id);
    drop(service);
    quiet(&sb);
}

/// The same answer sent twice in a row: the agent asks its next question in between, and the repeat does
/// not answer it, over HTTP or from the command line. With the revision of the new question it does.
#[test]
fn w1_the_same_answer_twice_never_answers_the_next_question() {
    let mut sb = setup();
    let ask = |q: &str| Act::tool("AskUserQuestion", json!({"questions": [{"question": q}]}));
    let turn = vec![
        ask("First question?"),
        ask("Second question?"),
        ask("Third question?"),
        Act::ok("finished after every answer"),
    ];
    let scenario = Scenario {
        turns: vec![turn],
        ..Scenario::default()
    };
    claude(&sb, &scenario);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let id = delegate(&sb, &service, "ask in a row");
    shows(&sb, &id, "First");
    let same = json!({"id": id, "text": "answer-yes"});
    let reply = http_json(&sb, &service, "task.answer", same.clone());
    assert!(reply.get("error").is_none(), "{reply}");
    let second = shows(&sb, &id, "Second");
    assert_eq!(second["question"]["lastAnswer"], "answer-yes");
    let reply = http_json(&sb, &service, "task.answer", same);
    assert_eq!(code(&reply), "conflict", "{reply}");
    let out = sb.cli(&["answer", &id, "answer-yes"]);
    assert_eq!(out.code, 2, "{}{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("Second question?"), "{}", out.stderr);
    assert!(out.stderr.contains("--expect-rev"), "{}", out.stderr);
    assert_eq!(given(&sb, &id, "\"req-2\""), "");
    assert_eq!(shows(&sb, &id, "Second")["question"], second["question"]);
    // Named, it is meant.
    let rev = stored(&sb, &id)["rev"].to_string();
    let out = sb.cli(&["answer", &id, "answer-yes", "--expect-rev", &rev]);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    shows(&sb, &id, "Third");
    assert!(given(&sb, &id, "\"req-2\"").contains("answer-yes"));
    // Another answer needs no revision; a stale one is refused from the command line too.
    let stale = sb.cli(&["answer", &id, "answer-no", "--expect-rev", "1"]);
    assert_eq!(stale.code, 2, "{}{}", stale.stdout, stale.stderr);
    let out = sb.cli(&["answer", &id, "answer-no"]);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let task = settled(&sb, &id);
    assert_eq!(task["state"], "done", "{task}");
    drop(service);
    quiet(&sb);
}
