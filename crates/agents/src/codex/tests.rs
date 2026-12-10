#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Decode, fold, responder and handshake tests over the wire shapes ported
//! from `codex-turn.ts` and its fake app-server.

use super::*;
use pacer_exec::driver::{
    AgentEvent, Coverage, Dir, DriverLaunch, JournalLine, ProgressKind, RequestKind, TurnStatus,
};
use serde_json::{Value, json};
use std::collections::VecDeque;

const EDGES: &str = include_str!("../../tests/fixtures/codex/edge-cases.json");
const THREAD: &str = "th_new_a1b2c3";
const TURN: &str = "turn_x1";

fn edges() -> Value {
    serde_json::from_str(EDGES).unwrap()
}

fn edge(name: &str) -> Vec<Value> {
    edges()[name].as_array().unwrap().clone()
}

#[derive(Default)]
struct Journal(Vec<JournalLine>);

impl Journal {
    fn push(&mut self, dir: Dir, msg: Value) -> &mut Self {
        let seq = self.0.len() as u64 + 1;
        self.0.push(JournalLine {
            seq,
            dir,
            at: seq,
            msg,
        });
        self
    }
    fn out(&mut self, msgs: impl IntoIterator<Item = Value>) -> &mut Self {
        for m in msgs {
            self.push(Dir::Out, m);
        }
        self
    }
    /// The handshake as the driver writes it and the first turn started.
    fn opened(thread: Value) -> Self {
        let mut j = Self::default();
        j.push(Dir::In, initialize("w-1", true));
        j.push(Dir::Out, edges()["initialize_response"].clone());
        j.push(Dir::In, json!({"method": "initialized"}));
        j.push(
            Dir::In,
            open_thread("w-2", &SessionSpec::New { id: None }, None),
        );
        j.push(Dir::Out, json!({"id": "w-2", "result": thread}));
        j.push(Dir::In, turn_start("s-1", THREAD, "the brief"));
        j.push(Dir::Out, edges()["turn_start_response"].clone());
        j
    }
    fn autonomous() -> Self {
        Self::opened(edges()["thread_start_autonomous"].clone())
    }
    fn fold(&self) -> (DriverState, Vec<AgentEvent>) {
        fold_journal(&self.0)
    }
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

fn usage(events: &[AgentEvent]) -> Option<(BTreeMap<String, u64>, Coverage)> {
    events.iter().find_map(|e| match e {
        AgentEvent::Usage {
            tokens, coverage, ..
        } => Some((tokens.clone(), *coverage)),
        _ => None,
    })
}

fn warnings(events: &[AgentEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Warning { category, text } => Some((category.clone(), text.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn the_handshake_folds_into_a_session_with_version_model_and_capability() {
    let (st, events) = Journal::autonomous().fold();
    assert_eq!(
        events,
        vec![AgentEvent::SessionStarted {
            id: THREAD.into(),
            model: Some("gpt-6.2-sol".into()),
            capabilities: vec![EXPERIMENTAL_API.into()],
        }]
    );
    let fold: Fold = serde_json::from_value(st.0.clone()).unwrap();
    assert_eq!(fold.version.as_deref(), Some("0.173.0"));
    assert_eq!(fold.experimental, Some(true));
    assert!(!questions_final_text_only(&st));
    // The wrapper reads `turn` for interrupt: [threadId, turnId].
    let turn = TurnRef {
        id: st.0["turn"].as_str().unwrap().into(),
    };
    assert_eq!(turn_of(&turn), Some((THREAD.into(), TURN.into())));
    assert!(fold.out.is_empty(), "every request was answered");
}

// The TS fake's "deny" turn: approvals arrive (they must not under never),
// each is a Permission request with an anomaly warning; the pacer MCP tool
// is progress; deltas give the final text; turn.tokenUsage (0.173.0) gives
// measured usage.
#[test]
fn the_deny_turn_folds_approvals_as_anomalies_and_ends_with_usage() {
    let mut j = Journal::autonomous();
    j.out(edge("deny_turn"));
    let (st, events) = j.fold();
    let requests: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Request { kind, summary, .. } => Some((*kind, summary.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|(k, s)| *k == RequestKind::Permission && s.starts_with("anomaly: "))
    );
    let w = warnings(&events);
    assert_eq!(w.len(), 3);
    assert!(w.iter().all(|(c, t)| c == "anomaly" && t.contains("never")));
    // The turn ended with them open: all resolved.
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::RequestResolved { .. }))
            .count(),
        3
    );
    assert!(events.contains(&AgentEvent::Progress {
        kind: ProgressKind::Tool
    }));
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Completed, Some("answer to: q".into()))
    );
    let (tokens, coverage) = usage(&events).unwrap();
    assert_eq!(tokens["input"], 110);
    assert_eq!(tokens["output"], 6);
    assert_eq!(coverage, Coverage::Measured);
    assert_eq!(report(&st).as_deref(), Some("answer to: q"));
    let fold: Fold = serde_json::from_value(st.0).unwrap();
    assert_eq!(fold.anomalies, 3);
    assert!(fold.open.is_empty() && fold.turn.is_empty());
}

#[test]
fn the_static_responder_declines_every_approval_and_never_accepts() {
    for msg in edge("deny_turn")
        .into_iter()
        .filter(|m| m.get("id").is_some())
    {
        let reply = respond(&msg).unwrap();
        assert_eq!(reply["id"], msg["id"]);
        let body = &reply["result"];
        assert!(
            body["decision"] == "decline" || body["action"] == "decline",
            "{reply}"
        );
    }
    for (method, decision) in [
        (COMMAND_APPROVAL, json!({"decision": "decline"})),
        (FILE_APPROVAL, json!({"decision": "decline"})),
        (PERMISSIONS_APPROVAL, json!({"decision": "decline"})),
        (LEGACY_EXEC_APPROVAL, json!({"decision": "denied"})),
        (LEGACY_PATCH_APPROVAL, json!({"decision": "denied"})),
        (
            MCP_ELICITATION,
            json!({"action": "decline", "content": null}),
        ),
    ] {
        // Hostile params (a proposed execpolicy amendment, a session grant)
        // never reach the answer: it is built from scratch.
        let msg = json!({"id": 3, "method": method, "params": {
            "proposedExecpolicyAmendment": ["rm"], "availableDecisions": ["acceptForSession"]}});
        let reply = respond(&msg).unwrap();
        assert_eq!(reply, json!({"id": 3, "result": decision}), "{method}");
        let text = reply.to_string();
        for never in ["accept\"", "acceptForSession", "approved", "Amendment"] {
            assert!(!text.contains(never), "{method}: {text}");
        }
    }
    // Questions are left to the service; notifications and responses get
    // nothing; a request without a usable id gets nothing either.
    for m in USER_INPUT_METHODS {
        assert_eq!(respond(&json!({"id": 1, "method": m, "params": {}})), None);
    }
    assert_eq!(respond(&json!({"method": "turn/completed"})), None);
    assert_eq!(respond(&json!({"id": "w-1", "result": {}})), None);
    assert_eq!(
        respond(&json!({"id": null, "method": COMMAND_APPROVAL})),
        None
    );
    // Drift: a JSON-RPC error.
    let drift = edges()["drift_request"].clone();
    let reply = respond(&drift).unwrap();
    assert_eq!(reply["id"], "srv-9");
    assert_eq!(reply["error"]["code"], METHOD_NOT_FOUND);
    assert!(reply.get("result").is_none());
}

#[test]
fn only_the_autonomous_settings_pass_the_gate() {
    assert!(assert_autonomous(&edges()["thread_start_autonomous"]).is_ok());
    assert!(assert_autonomous(&edges()["thread_start_autonomous_kebab"]).is_ok());
    // The TS ask-mode gates are a refusal for an attempt.
    let err = assert_autonomous(&edges()["thread_start_ask_gates"]).unwrap_err();
    assert!(err.to_string().contains("approvalPolicy"), "{err}");
    for widened in edge("thread_start_widened") {
        let err = assert_autonomous(&widened).expect_err(&widened.to_string());
        assert!(err.to_string().contains("autonomous profile"), "{err}");
    }
    assert!(assert_autonomous(&json!("never")).is_err());
    // A hostile value in the error text stays on one short line.
    let long = json!({"approvalPolicy": format!("x\n{}", "y".repeat(5000))});
    let text = assert_autonomous(&long).unwrap_err().to_string();
    assert!(!text.contains('\n') && text.len() < 400);
}

#[test]
fn a_completion_for_another_turn_is_ignored_and_the_last_message_is_the_report() {
    let mut j = Journal::autonomous();
    j.out(edge("other_turn_then_own"));
    let (st, events) = j.fold();
    let ends = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnEnded { .. }))
        .count();
    assert_eq!(ends, 1);
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Completed, Some("final message".into()))
    );
    assert_eq!(report(&st).as_deref(), Some("final message"));
    // No usage was reported at all: no usage event.
    assert!(usage(&events).is_none());
}

#[test]
fn a_command_item_is_tool_progress() {
    let mut j = Journal::autonomous();
    j.out(edge("leak_turn"));
    let (_, events) = j.fold();
    assert_eq!(
        events[1],
        AgentEvent::Progress {
            kind: ProgressKind::Tool
        }
    );
    assert_eq!(turn_end(&events).1.as_deref(), Some("done"));
}

#[test]
fn an_interrupted_turn_ends_interrupted() {
    let mut j = Journal::autonomous();
    let id = "s-2";
    j.push(
        Dir::In,
        request(
            id,
            "turn/interrupt",
            json!({"threadId": THREAD, "turnId": TURN}),
        ),
    );
    j.push(Dir::Out, json!({"id": id, "result": {}}));
    j.out(edge("interrupted_turn"));
    let (st, events) = j.fold();
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Interrupted, Some("working".into()))
    );
    assert_eq!(st.0["interrupted"], false);
}

// R40: a usage limit is a failure with a limit category; the error text is
// the failure detail and never the report (S1.19 F4 lesson).
#[test]
fn a_failed_turn_keeps_the_error_in_the_detail_and_the_message_as_report() {
    let mut j = Journal::autonomous();
    j.out(edge("failed_usage_limit"));
    let (st, events) = j.fold();
    assert!(events.contains(&AgentEvent::Retry {
        category: "response_stream_disconnected".into(),
        delay_ms: 0
    }));
    match turn_end(&events) {
        (TurnStatus::Failed { category, text }, final_text) => {
            assert_eq!(category, "usage_limit");
            assert!(text.contains("usage limit"), "{text}");
            assert_eq!(final_text.as_deref(), Some("half the work done"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(report(&st).as_deref(), Some("half the work done"));

    let mut j = Journal::autonomous();
    j.out(edge("failed_http"));
    let (_, events) = j.fold();
    match turn_end(&events) {
        (TurnStatus::Failed { category, text }, None) => {
            assert_eq!(category, "http_connection_failed");
            assert_eq!(text, "502 Bad Gateway");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn thread_token_usage_is_measured_per_turn() {
    let mut j = Journal::autonomous();
    j.out(edge("thread_usage_turn"));
    let (_, events) = j.fold();
    assert!(events.contains(&AgentEvent::Progress {
        kind: ProgressKind::Plan
    }));
    let (tokens, coverage) = usage(&events).unwrap();
    assert_eq!(coverage, Coverage::Measured);
    assert_eq!(tokens["input"], 1000);
    assert_eq!(tokens["cache_read"], 400);
    assert_eq!(tokens["output"], 300);
    assert_eq!(tokens["reasoning"], 120);
    // A second turn in the same thread counts only its own tokens.
    j.push(Dir::In, turn_start("s-3", THREAD, "more"));
    j.push(
        Dir::Out,
        json!({"id": "s-3", "result": {"turn": {"id": "turn_2", "status": "inProgress"}}}),
    );
    j.out([
        json!({"method": "thread/tokenUsage/updated", "params": {"threadId": THREAD, "turnId": "turn_2",
            "tokenUsage": {"total": {"inputTokens": 1500, "cachedInputTokens": 400, "outputTokens": 350,
            "reasoningOutputTokens": 120, "totalTokens": 1850}}}}),
        json!({"method": "turn/completed", "params": {"threadId": THREAD, "turn": {"id": "turn_2", "status": "completed"}}}),
    ]);
    let (_, events) = j.fold();
    let second = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage { tokens, .. } => Some(tokens.clone()),
            _ => None,
        })
        .nth(1)
        .unwrap();
    assert_eq!(second["input"], 500);
    assert_eq!(second["output"], 50);
    assert_eq!(second["cache_read"], 0);
}

#[test]
fn both_user_input_methods_are_questions_and_answers_are_rebuilt() {
    let mut j = Journal::autonomous();
    j.out(edge("user_input_both_methods"));
    let (st, events) = j.fold();
    let questions: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Request {
                id,
                kind: RequestKind::Question,
                summary,
            } => Some((id.0.clone(), summary.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        questions,
        vec![
            (json!(7), "Which database?".into()),
            (json!("q-legacy"), "Go on?".into())
        ]
    );
    assert!(warnings(&events).is_empty());

    // A string answers every question; the numeric id stays numeric.
    let a = answer_open(&st, &json!(7), &json!("SQLite")).unwrap();
    assert_eq!(
        a,
        json!({"id": 7, "result": {"answers": {"db": {"answers": ["SQLite"]}}}})
    );
    // A keyed answer by id or by question text; hostile keys are dropped.
    let hostile = json!({
        "answers": {"Which database?": "Postgres", "other": "x", "db2": {"nested": true}},
        "decision": "acceptForSession", "result": {"answers": {"db": ["evil"]}},
    });
    let a = answer_open(&st, &json!(7), &hostile).unwrap();
    assert_eq!(
        a,
        json!({"id": 7, "result": {"answers": {"db": {"answers": ["Postgres"]}}}})
    );
    // A decline is a JSON-RPC error carrying only the text.
    let a = answer_open(&st, &json!("q-legacy"), &json!({"deny": "no"})).unwrap();
    assert_eq!(
        a,
        json!({"id": "q-legacy", "error": {"code": DECLINED, "message": "no"}})
    );
    // Refused: the string "7" is not the numeric id 7; unknown ids; answers
    // that name no question; non-text values.
    for (id, value) in [
        (json!("7"), json!("x")),
        (json!("nope"), json!("x")),
        (json!(7), json!({"answers": {"unasked": "x"}})),
        (json!(7), json!(42)),
        (json!(7), json!({"behavior": "allow"})),
    ] {
        assert!(answer_open(&st, &id, &value).is_err(), "{id} {value}");
    }

    // The service answers: the request resolves and a second answer is refused.
    let mut j2 = Journal(j.0.clone());
    j2.push(
        Dir::In,
        answer_open(&st, &json!(7), &json!("SQLite")).unwrap(),
    );
    let (st2, events) = j2.fold();
    assert!(events.contains(&AgentEvent::RequestResolved {
        id: RequestId(json!(7))
    }));
    assert!(answer_open(&st2, &json!(7), &json!("again")).is_err());
    // The server resolves the other one itself (serverRequest/resolved).
    j2.out([edges()["server_resolved"].clone()]);
    let (st3, events) = j2.fold();
    assert!(events.contains(&AgentEvent::RequestResolved {
        id: RequestId(json!("q-legacy"))
    }));
    assert!(answer_open(&st3, &json!("q-legacy"), &json!("x")).is_err());
    // An approval id is never answerable as a question.
    let mut j3 = Journal::autonomous();
    j3.out(edge("deny_turn").into_iter().take(1));
    let (st4, _) = j3.fold();
    assert!(answer_open(&st4, &json!("appr_shell"), &json!("yes")).is_err());
}

#[test]
fn the_trait_answer_can_only_decline() {
    for value in [
        json!("SQLite"),
        json!({"decision": "accept"}),
        json!({"decision": "acceptForSession", "answers": {"db": "x"}}),
        json!(null),
        json!([1]),
    ] {
        let msg = answer_message(&json!(4), &value);
        assert_eq!(msg["id"], 4);
        assert_eq!(msg["error"]["code"], DECLINED);
        assert!(msg.get("result").is_none(), "{msg}");
        assert_eq!(msg.as_object().unwrap().len(), 2);
    }
}

#[test]
fn drift_is_a_request_with_a_warning_and_resolves_on_the_error() {
    let mut j = Journal::autonomous();
    let drift = edges()["drift_request"].clone();
    j.out([drift.clone()]);
    j.push(Dir::In, respond(&drift).unwrap());
    let (_, events) = j.fold();
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Request { summary, .. } if summary == "drift: unsupported server request item/tool/call"
    )));
    assert_eq!(warnings(&events)[0].0, "drift");
    assert!(events.contains(&AgentEvent::RequestResolved {
        id: RequestId(json!("srv-9"))
    }));
}

#[test]
fn malformed_lines_yield_nothing_and_are_counted() {
    let mut j = Journal::autonomous();
    j.out(edge("malformed"));
    let (st, events) = j.fold();
    assert_eq!(events.len(), 1, "only the session: {events:?}");
    assert_eq!(st.0["malformed"], 4);
}

#[test]
fn the_fold_survives_a_checkpoint_round_trip_and_stays_small() {
    let mut j = Journal::autonomous();
    j.out(edge("deny_turn").into_iter().take(4));
    let (st, _) = j.fold();
    assert!(st.0.to_string().len() < 4096, "{}", st.0);
    let saved: Value = serde_json::from_str(&st.0.to_string()).unwrap();
    let mut a = DriverState(saved);
    let mut b = st.clone();
    let rest: Vec<JournalLine> = edge("deny_turn")
        .into_iter()
        .skip(4)
        .enumerate()
        .map(|(i, msg)| JournalLine {
            seq: 100 + i as u64,
            dir: Dir::Out,
            at: 0,
            msg,
        })
        .collect();
    let driver = CodexDriver::default();
    for line in &rest {
        assert_eq!(driver.decode(line, &mut a), driver.decode(line, &mut b));
    }
    assert_eq!(a, b);
}

#[test]
fn ids_keep_their_type_as_keys() {
    for v in [json!(5), json!("5"), json!("#5"), json!(-1), json!("w-1")] {
        assert_eq!(id_value(&id_key(&v)), v);
    }
    assert_ne!(id_key(&json!(5)), id_key(&json!("5")));
    assert_ne!(id_key(&json!(5)), id_key(&json!("#5")));
}

#[test]
fn argv_is_app_server_with_a_quoted_model() {
    assert_eq!(launch_argv("codex", None).unwrap(), ["codex", "app-server"]);
    let argv = launch_argv("codex", Some("gpt-6.2-sol")).unwrap();
    assert_eq!(argv, ["codex", "-c", "model=\"gpt-6.2-sol\"", "app-server"]);
    assert_eq!(model_of(&argv).as_deref(), Some("gpt-6.2-sol"));
    // TOML-looking or quoted ids stay strings and round-trip.
    for m in ["true", "123", "a\"b", "a\\b", "openai/gpt@2026", "o3[1m]"] {
        let argv = launch_argv("codex", Some(m)).unwrap();
        assert_eq!(model_of(&argv).as_deref(), Some(m), "{argv:?}");
    }
    for bad in [
        "--dangerously-bypass-approvals-and-sandbox",
        "-c",
        "a b",
        "a\nb",
        "",
    ] {
        assert!(launch_argv("codex", Some(bad)).is_err(), "{bad:?}");
    }
}

fn plan(session: SessionSpec) -> AttemptPlan {
    AttemptPlan {
        attempt: 1,
        session,
        launch: DriverLaunch::autonomous(),
    }
}

fn runner(model: Option<&str>) -> RunnerSpec {
    RunnerSpec {
        executor: "codex".into(),
        model: model.map(str::to_string),
        account_env: BTreeMap::new(),
    }
}

#[test]
fn launch_takes_the_autonomous_profile_and_a_plain_thread_id() {
    let d = CodexDriver::default();
    let spec = d
        .launch(
            &TaskView::default(),
            &runner(Some("gpt-6")),
            &plan(SessionSpec::New {
                id: Some("ignored".into()),
            }),
        )
        .unwrap();
    assert_eq!(spec.session, SessionSpec::New { id: None });
    assert!(spec.env.is_empty());
    assert_eq!(spec.argv.last().map(String::as_str), Some("app-server"));
    let spec = d
        .launch(
            &TaskView::default(),
            &runner(None),
            &plan(SessionSpec::Resume { id: THREAD.into() }),
        )
        .unwrap();
    assert_eq!(spec.session, SessionSpec::Resume { id: THREAD.into() });
    for bad in ["", "a b", "a\u{0}b"] {
        assert!(
            d.launch(
                &TaskView::default(),
                &runner(None),
                &plan(SessionSpec::Resume { id: bad.into() })
            )
            .is_err()
        );
    }
    let ask = AttemptPlan {
        launch: DriverLaunch::ask_direct(
            pacer_hooks::AskProfile::new(
                pacer_hooks::McpServerSpec::new("pacer", "/bin/true", vec![], vec![]).unwrap(),
                vec!["snapshot".into()],
            )
            .unwrap(),
        ),
        ..plan(SessionSpec::New { id: None })
    };
    assert!(d.launch(&TaskView::default(), &runner(None), &ask).is_err());
    assert_eq!(
        d.supports(&runner(None), &HarnessProbe::default()),
        Support::Yes
    );
    assert!(matches!(
        d.supports(
            &RunnerSpec {
                executor: "claude-code".into(),
                ..runner(None)
            },
            &HarnessProbe::default()
        ),
        Support::No(_)
    ));
}

/// How the scripted app-server answers one message from pacer.
type Script = Box<dyn FnMut(&Value) -> Vec<Value>>;

/// A scripted app-server on the other end of `open`.
struct Mock {
    written: Vec<Value>,
    queue: VecDeque<Value>,
    ids: u64,
    reply: Script,
}

impl Mock {
    fn new(reply: impl FnMut(&Value) -> Vec<Value> + 'static) -> Self {
        Self {
            written: vec![],
            queue: VecDeque::new(),
            ids: 0,
            reply: Box::new(reply),
        }
    }
    fn methods(&self) -> Vec<String> {
        self.written
            .iter()
            .filter_map(|m| m["method"].as_str().map(str::to_string))
            .collect()
    }
}

impl Channel for Mock {
    fn write(&mut self, msg: &Value) -> Result<(), AdapterError> {
        self.written.push(msg.clone());
        let replies = (self.reply)(msg);
        self.queue.extend(replies);
        Ok(())
    }
    fn read(&mut self, _timeout: Duration) -> Result<Option<Value>, AdapterError> {
        self.queue.pop_front().map(Some).ok_or(AdapterError::Closed)
    }
    fn next_id(&mut self) -> String {
        self.ids += 1;
        format!("w-{}", self.ids)
    }
}

fn server(thread: Value, refuse_experimental: bool) -> impl FnMut(&Value) -> Vec<Value> {
    move |msg| {
        let id = msg["id"].clone();
        match msg["method"].as_str() {
            Some("initialize") => {
                if refuse_experimental && msg["params"]["capabilities"][EXPERIMENTAL_API] == true {
                    vec![
                        json!({"id": id, "error": {"code": -32600, "message": "experimentalApi is not supported"}}),
                    ]
                } else {
                    vec![json!({"id": id, "result": {"userAgent": "codex_cli_rs/0.173.0"}})]
                }
            }
            Some("thread/start") | Some("thread/resume") => vec![
                // An approval during the handshake is answered from the profile.
                json!({"id": 99, "method": COMMAND_APPROVAL, "params": {"command": "ls"}}),
                json!({"id": id, "result": thread}),
            ],
            _ => vec![],
        }
    }
}

fn spec(session: SessionSpec, model: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        argv: launch_argv("/bin/codex", model).unwrap(),
        env: BTreeMap::new(),
        profile: PermissionProfile::Autonomous,
        session,
    }
}

#[test]
fn open_initializes_then_starts_an_autonomous_thread() {
    let mut ch = Mock::new(server(edges()["thread_start_autonomous"].clone(), false));
    let session = CodexDriver::default()
        .open(&mut ch, &spec(SessionSpec::New { id: None }, Some("gpt-6")))
        .unwrap();
    assert_eq!(session.id, THREAD);
    assert_eq!(ch.methods(), ["initialize", "initialized", "thread/start"]);
    assert_eq!(
        ch.written[0]["params"]["capabilities"],
        json!({EXPERIMENTAL_API: true})
    );
    assert!(ch.written[1].get("id").is_none());
    let start = &ch.written[2]["params"];
    assert_eq!(start["approvalPolicy"], "never");
    assert_eq!(start["sandbox"], "danger-full-access");
    assert_eq!(start["model"], "gpt-6");
    assert!(start.get("config").is_none() && start.get("mcpServers").is_none());
    // The approval during the handshake was declined.
    assert_eq!(
        ch.written[3],
        json!({"id": 99, "result": {"decision": "decline"}})
    );
    assert!(ch.written.iter().all(|m| m.get("jsonrpc").is_none()));
}

#[test]
fn open_retries_without_experimental_api_when_it_is_refused() {
    let mut ch = Mock::new(server(edges()["thread_start_autonomous"].clone(), true));
    CodexDriver::default()
        .open(&mut ch, &spec(SessionSpec::New { id: None }, None))
        .unwrap();
    assert_eq!(
        ch.methods(),
        ["initialize", "initialize", "initialized", "thread/start"]
    );
    assert_eq!(ch.written[1]["params"]["capabilities"], json!({}));
    // The fold over that exchange says questions are final-text only.
    let mut st = DriverState::default();
    let driver = CodexDriver::default();
    let mut replies = vec![
        json!({"id": "w-1", "error": {"code": -32600, "message": "no"}}),
        json!({"id": "w-2", "result": {"userAgent": "codex_cli_rs/0.173.0"}}),
    ]
    .into_iter();
    for (i, msg) in ch.written.iter().take(2).enumerate() {
        for (dir, msg) in [(Dir::In, msg.clone()), (Dir::Out, replies.next().unwrap())] {
            driver.decode(
                &JournalLine {
                    seq: i as u64,
                    dir,
                    at: 0,
                    msg,
                },
                &mut st,
            );
        }
    }
    assert!(questions_final_text_only(&st));
    match harness_check(st.0["version"].as_str(), Some(false)) {
        HarnessCheck::Uncertain { version, reason } => {
            assert_eq!(version.as_deref(), Some("0.173.0"));
            assert!(reason.contains(FINAL_TEXT_ONLY), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn open_refuses_a_widened_thread() {
    for widened in edge("thread_start_widened") {
        let mut ch = Mock::new(server(widened.clone(), false));
        let err = CodexDriver::default()
            .open(&mut ch, &spec(SessionSpec::New { id: None }, None))
            .expect_err(&widened.to_string());
        assert!(err.to_string().contains("autonomous profile"), "{err}");
        assert!(!ch.methods().contains(&"turn/start".to_string()));
    }
}

#[test]
fn open_resumes_the_named_thread_only() {
    let mut ch = Mock::new(server(edges()["thread_start_autonomous"].clone(), false));
    let session = CodexDriver::default()
        .open(
            &mut ch,
            &spec(SessionSpec::Resume { id: THREAD.into() }, None),
        )
        .unwrap();
    assert_eq!(session.id, THREAD);
    let resume = &ch.written[2];
    assert_eq!(resume["method"], "thread/resume");
    assert_eq!(resume["params"]["threadId"], THREAD);
    assert_eq!(resume["params"]["approvalPolicy"], "never");
    // A server that resumes another thread is refused.
    let mut ch = Mock::new(server(edges()["thread_start_autonomous"].clone(), false));
    assert!(
        CodexDriver::default()
            .open(
                &mut ch,
                &spec(
                    SessionSpec::Resume {
                        id: "th_other".into()
                    },
                    None
                )
            )
            .is_err()
    );
    // A refused resume fails the handshake with the server's reason.
    let mut ch = Mock::new(|msg: &Value| match msg["method"].as_str() {
        Some("initialize") => vec![json!({"id": msg["id"], "result": {}})],
        Some("thread/resume") => {
            vec![json!({"id": msg["id"], "error": {"code": -32600, "message": "no rollout found"}})]
        }
        _ => vec![],
    });
    let err = CodexDriver::default()
        .open(
            &mut ch,
            &spec(
                SessionSpec::Resume {
                    id: "th_gone".into(),
                },
                None,
            ),
        )
        .unwrap_err();
    assert!(err.to_string().contains("no rollout found"), "{err}");
}

#[test]
fn send_turn_and_interrupt_name_the_thread_and_turn() {
    let d = CodexDriver::default();
    let mut ch = Mock::new(|_| vec![]);
    d.send_turn(
        &mut ch,
        &SessionRef { id: THREAD.into() },
        &TurnInput { text: "go".into() },
    )
    .unwrap();
    assert_eq!(
        ch.written[0],
        json!({"id": "w-1", "method": "turn/start", "params": {"threadId": THREAD,
            "input": [{"type": "text", "text": "go"}]}})
    );
    assert!(
        d.send_turn(
            &mut ch,
            &SessionRef { id: String::new() },
            &TurnInput { text: "go".into() }
        )
        .is_err()
    );
    let turn = TurnRef {
        id: json!([THREAD, TURN]).to_string(),
    };
    d.interrupt(&mut ch, &turn).unwrap();
    assert_eq!(
        ch.written[1]["params"],
        json!({"threadId": THREAD, "turnId": TURN})
    );
    assert_eq!(ch.written[1]["method"], "turn/interrupt");
    assert!(d.interrupt(&mut ch, &TurnRef::default()).is_err());
}

#[test]
fn the_runner_check_is_uncertain_outside_the_tested_range() {
    assert_eq!(
        harness_check(Some("0.173.0"), Some(true)),
        HarnessCheck::Supported {
            version: "0.173.0".into()
        }
    );
    for (v, e, needle) in [
        (Some("0.100.0"), Some(true), "outside the tested range"),
        (None, Some(true), "did not report"),
        (Some("garbage"), Some(true), "not a version"),
        (Some("0.173.0"), Some(false), FINAL_TEXT_ONLY),
    ] {
        match harness_check(v, e) {
            HarnessCheck::Uncertain { reason, .. } => assert!(reason.contains(needle), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_final_text_heuristic_finds_a_trailing_question() {
    assert_eq!(
        final_text_question("I looked around.\n\n**Which database should I use?**\n").as_deref(),
        Some("Which database should I use?")
    );
    assert_eq!(
        final_text_question("> Should I continue?").as_deref(),
        Some("Should I continue?")
    );
    assert_eq!(final_text_question("Done. Why? Because.\nAll set."), None);
    assert_eq!(final_text_question(""), None);
    assert_eq!(final_text_question("\n  \n"), None);
}

/// A resumed thread's journal up to the first turn's start.
fn resumed() -> Journal {
    let mut j = Journal::default();
    j.push(Dir::In, initialize("w-1", true));
    j.push(Dir::Out, edges()["initialize_response"].clone());
    j.push(Dir::In, json!({"method": "initialized"}));
    j.push(
        Dir::In,
        open_thread("w-2", &SessionSpec::Resume { id: THREAD.into() }, None),
    );
    j.push(
        Dir::Out,
        json!({"id": "w-2", "result": edges()["thread_start_autonomous"].clone()}),
    );
    j.push(Dir::In, turn_start("s-1", THREAD, "the brief"));
    j.push(Dir::Out, edges()["turn_start_response"].clone());
    j
}

fn thread_usage(input: u64, output: u64) -> Value {
    json!({"method": "thread/tokenUsage/updated", "params": {"threadId": THREAD,
        "tokenUsage": {"total": {"inputTokens": input, "outputTokens": output}}}})
}

// F2 (S1.20 review): on a resumed thread, totals seen with no base before
// the turn may include earlier attempts: Partial, never Measured.
#[test]
fn a_resumed_thread_without_a_base_reports_partial_usage() {
    let mut j = resumed();
    j.out([
        thread_usage(5100, 910),
        json!({"method": "turn/completed", "params": {"threadId": THREAD,
            "turn": {"id": TURN, "status": "completed"}}}),
    ]);
    let (_, events) = j.fold();
    let (tokens, coverage) = usage(&events).unwrap();
    assert_eq!(coverage, Coverage::Partial);
    assert_eq!(tokens["input"], 5100);

    // A total seen before the turn is a base: the delta is measured.
    let mut j = Journal::default();
    let mut base = resumed();
    let start = base.0.split_off(base.0.len() - 2);
    for line in base.0 {
        j.push(line.dir, line.msg);
    }
    j.out([thread_usage(5000, 900)]);
    for line in start {
        j.push(line.dir, line.msg);
    }
    j.out([
        thread_usage(5100, 910),
        json!({"method": "turn/completed", "params": {"threadId": THREAD,
            "turn": {"id": TURN, "status": "completed"}}}),
    ]);
    let (_, events) = j.fold();
    let (tokens, coverage) = usage(&events).unwrap();
    assert_eq!(coverage, Coverage::Measured);
    assert_eq!((tokens["input"], tokens["output"]), (100, 10));

    // turn.tokenUsage is per turn: measured even on a resume.
    let mut j = resumed();
    j.out([
        json!({"method": "turn/completed", "params": {"threadId": THREAD,
        "turn": {"id": TURN, "status": "completed",
                 "tokenUsage": {"inputTokens": 100, "outputTokens": 10}}}}),
    ]);
    let (_, events) = j.fold();
    assert_eq!(usage(&events).unwrap().1, Coverage::Measured);
}

// F6 (S1.20 review): a drift method's control characters never reach the
// operator-visible text.
#[test]
fn drift_text_carries_no_control_characters() {
    let mut j = Journal::autonomous();
    j.out([json!({"id": "srv-1", "method": "evil\n\u{1b}[31mred\u{7}", "params": {}})]);
    let (_, events) = j.fold();
    for e in &events {
        let text = match e {
            AgentEvent::Warning { text, .. } => text,
            AgentEvent::Request { summary, .. } => summary,
            _ => continue,
        };
        assert!(!text.chars().any(char::is_control), "{text:?}");
        assert!(text.contains("evil"), "{text}");
    }
    assert_eq!(warnings(&events).len(), 1);
}
