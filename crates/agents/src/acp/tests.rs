#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Argv, responder, decode and fold, and handshake tests, over frames ported
//! from `test/fixtures/opencode-acp.mjs`.

use super::*;
use pacer_exec::driver::{
    AgentEvent, Coverage, Dir, DriverLaunch, JournalLine, ProgressKind, RequestKind, TurnStatus,
};
use pacer_hooks::{AskProfile, McpServerSpec};
use serde_json::{Value, json};
use std::collections::VecDeque;

const FIXTURE: &str = include_str!("../../tests/fixtures/acp/opencode.json");

fn fx() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

fn plan(session: SessionSpec) -> AttemptPlan {
    AttemptPlan {
        attempt: 1,
        session,
        launch: DriverLaunch::autonomous(),
    }
}

fn runner(executor: &str, model: Option<&str>) -> RunnerSpec {
    RunnerSpec {
        executor: executor.into(),
        model: model.map(str::to_string),
        account_env: Default::default(),
    }
}

fn task(cwd: &str) -> TaskView {
    TaskView {
        cwd: cwd.into(),
        ..TaskView::default()
    }
}

fn launch(executor: &str, model: Option<&str>, session: SessionSpec) -> LaunchSpec {
    AcpDriver::default()
        .launch(
            &task("/work/repo"),
            &runner(executor, model),
            &plan(session),
        )
        .unwrap()
}

// ---- argv and launch ----------------------------------------------------

#[test]
fn the_argv_table_for_opencode_and_grok() {
    let spec = launch(
        "opencode",
        Some("prov/model-1"),
        SessionSpec::New { id: None },
    );
    assert_eq!(spec.argv, ["opencode", "acp", "--cwd", "/work/repo"]);
    assert_eq!(spec.session, SessionSpec::New { id: None });
    let config: Value = serde_json::from_str(&spec.env[OPENCODE_CONFIG_ENV]).unwrap();
    assert_eq!(
        config,
        json!({"default_agent": "build", "model": "prov/model-1"})
    );
    assert_eq!(spec.env.len(), 2);
    assert_eq!(spec.env[OPENCODE_QUESTION_ENV], "false");

    let spec = launch(
        "grok",
        Some("grok-4"),
        SessionSpec::Resume { id: "s1".into() },
    );
    assert_eq!(
        spec.argv,
        [
            "grok",
            "--cwd",
            "/work/repo",
            "--model",
            "grok-4",
            "agent",
            "stdio"
        ]
    );
    assert!(spec.env.is_empty());
    assert_eq!(spec.session, SessionSpec::Resume { id: "s1".into() });
    let spec = launch("grok", None, SessionSpec::New { id: None });
    assert_eq!(spec.argv, ["grok", "--cwd", "/work/repo", "agent", "stdio"]);
}

#[test]
fn the_launch_env_never_carries_a_token_or_a_grant() {
    for executor in ["opencode", "grok"] {
        let spec = launch(executor, Some("m"), SessionSpec::New { id: None });
        for key in spec.env.keys() {
            assert!(!key.starts_with("PACER_"), "{key}");
        }
    }
}

#[test]
fn cursor_stays_excluded_until_its_argv_is_verified() {
    let d = AcpDriver::default();
    let probe = HarnessProbe::default();
    assert_eq!(
        d.supports(&runner("cursor", None), &probe),
        Support::No("cursor ACP not verified in this build".into())
    );
    assert!(d.supports(&runner("opencode", None), &probe) == Support::Yes);
    assert!(d.supports(&runner("grok", None), &probe) == Support::Yes);
    assert!(matches!(
        d.supports(&runner("agy", None), &probe),
        Support::No(_)
    ));
    let err = d
        .launch(
            &task("/work"),
            &runner("cursor", None),
            &plan(SessionSpec::New { id: None }),
        )
        .unwrap_err();
    assert!(err.to_string().contains("cursor ACP not verified"));
}

#[test]
fn argv_values_that_could_be_flags_or_break_the_line_are_refused() {
    let d = AcpDriver::default();
    let try_launch = |cwd: &str, model: Option<&str>| {
        d.launch(
            &task(cwd),
            &runner("grok", model),
            &plan(SessionSpec::New { id: None }),
        )
    };
    assert!(
        try_launch("/work/a b", None).is_ok(),
        "a path may have spaces"
    );
    for cwd in ["", "relative", "-rf", "/a\nb", "/a\u{0}b"] {
        assert!(try_launch(cwd, None).is_err(), "{cwd:?}");
    }
    for model in ["-x", "a b", "", "a\tb", "a\u{0}b"] {
        assert!(try_launch("/work", Some(model)).is_err(), "{model:?}");
    }
    assert!(try_launch("/work", Some("claude-opus-4-1@20250805")).is_ok());
    // A session id with control characters is refused too.
    let bad = d.launch(
        &task("/work"),
        &runner("opencode", None),
        &plan(SessionSpec::Resume { id: "a\nb".into() }),
    );
    assert!(bad.is_err());
    // Ask is not a wrapper profile.
    let server = McpServerSpec::new("pacer", "/bin/true", vec![], vec![]).unwrap();
    let PermissionProfile::Ask(profile) =
        PermissionProfile::Ask(AskProfile::new(server, vec!["snapshot".into()]).unwrap())
    else {
        unreachable!()
    };
    let mut ask = plan(SessionSpec::New { id: None });
    ask.launch = DriverLaunch::ask_direct(profile);
    assert!(
        d.launch(&task("/work"), &runner("grok", None), &ask)
            .is_err()
    );
}

#[test]
fn cwd_and_model_are_read_back_from_argv_and_config() {
    let argv: Vec<String> = ["opencode", "acp", "--cwd", "/work/repo"]
        .map(String::from)
        .into();
    assert_eq!(cwd_of(&argv), Some("/work/repo"));
    assert_eq!(cwd_of(&["opencode".to_string()]), None);
    let relative: Vec<String> = ["x", "--cwd", "rel"].map(String::from).into();
    assert_eq!(cwd_of(&relative), None);
    assert_eq!(
        configured_model(Some(r#"{"default_agent":"build","model":"p/m"}"#)).as_deref(),
        Some("p/m")
    );
    assert_eq!(configured_model(Some(r#"{"default_agent":"build"}"#)), None);
    assert_eq!(configured_model(Some("not json")), None);
    assert_eq!(configured_model(None), None);
}

// ---- the static responder -----------------------------------------------

fn perm(kind: Option<&str>, options: Value) -> Value {
    let mut call = json!({"toolCallId": "t1", "title": "a tool"});
    if let Some(k) = kind {
        call["kind"] = k.into();
    }
    json!({"jsonrpc": "2.0", "id": "p1", "method": "session/request_permission",
        "params": {"sessionId": "s", "toolCall": call, "options": options}})
}

fn std_options() -> Value {
    json!([
        {"optionId": "once", "kind": "allow_once", "name": "Allow once"},
        {"optionId": "always", "kind": "allow_always", "name": "Always"},
        {"optionId": "reject", "kind": "reject_once", "name": "Reject"},
        {"optionId": "never", "kind": "reject_always", "name": "Never"},
    ])
}

fn outcome(reply: &Value) -> (&str, Option<&str>) {
    let o = &reply["result"]["outcome"];
    (
        o["outcome"].as_str().unwrap(),
        o.get("optionId").and_then(Value::as_str),
    )
}

#[test]
fn allow_once_for_exactly_the_kinds_todays_launch_approves() {
    let auto = PermissionProfile::Autonomous;
    for kind in ALLOWED_KINDS {
        let reply = respond(&perm(Some(kind), std_options()), &auto, false).unwrap();
        assert_eq!(outcome(&reply), ("selected", Some("once")), "{kind}");
    }
    assert_eq!(
        ALLOWED_KINDS,
        [
            "read", "edit", "delete", "move", "search", "execute", "think", "fetch", "other"
        ]
    );
}

#[test]
fn switch_mode_unknown_and_missing_kinds_are_rejected_once() {
    let auto = PermissionProfile::Autonomous;
    for kind in [
        Some("switch_mode"),
        Some("teleport"),
        Some("Edit"),
        Some(""),
        None,
    ] {
        let reply = respond(&perm(kind, std_options()), &auto, false).unwrap();
        assert_eq!(outcome(&reply), ("selected", Some("reject")), "{kind:?}");
    }
    // A non-string kind is missing.
    let mut msg = perm(Some("edit"), std_options());
    msg["params"]["toolCall"]["kind"] = json!(["edit"]);
    let reply = respond(&msg, &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("selected", Some("reject")));
}

#[test]
fn a_request_without_allow_once_is_rejected_and_allow_always_is_never_chosen() {
    let auto = PermissionProfile::Autonomous;
    let only_always = json!([
        {"optionId": "always", "kind": "allow_always", "name": "Always"},
        {"optionId": "reject", "kind": "reject_once", "name": "Reject"},
    ]);
    let reply = respond(&perm(Some("edit"), only_always), &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("selected", Some("reject")));
    // Nothing usable at all: cancelled, not a guess.
    let none = json!([{"optionId": "always", "kind": "allow_always", "name": "Always"}]);
    let reply = respond(&perm(Some("edit"), none), &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("cancelled", None));
    let reply = respond(&perm(Some("edit"), json!("nope")), &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("cancelled", None));
    // reject_always is not reject_once.
    let only_never = json!([{"optionId": "never", "kind": "reject_always", "name": "Never"}]);
    let reply = respond(&perm(Some("switch_mode"), only_never), &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("cancelled", None));
}

#[test]
fn the_reply_is_built_from_scratch() {
    let auto = PermissionProfile::Autonomous;
    let mut msg = perm(Some("edit"), std_options());
    msg["params"]["options"][0]["extra"] = json!({"updatedPermissions": ["x"]});
    msg["params"]["_meta"] = json!({"approve": "everything"});
    let reply = respond(&msg, &auto, false).unwrap();
    assert_eq!(
        reply,
        json!({"jsonrpc": "2.0", "id": "p1",
            "result": {"outcome": {"outcome": "selected", "optionId": "once"}}})
    );
}

#[test]
fn after_a_cancel_every_permission_request_is_cancelled() {
    let auto = PermissionProfile::Autonomous;
    let reply = respond(&perm(Some("edit"), std_options()), &auto, true).unwrap();
    assert_eq!(outcome(&reply), ("cancelled", None));
}

#[test]
fn an_unknown_request_gets_method_not_found_and_notifications_get_nothing() {
    let auto = PermissionProfile::Autonomous;
    for method in ["fs/read_text_file", "terminal/create", "session/elicit_v9"] {
        let reply = respond(
            &json!({"jsonrpc": "2.0", "id": 3, "method": method, "params": {}}),
            &auto,
            false,
        )
        .unwrap();
        assert_eq!(reply["id"], 3);
        assert_eq!(reply["error"]["code"], -32601, "{method}");
        assert!(reply.get("result").is_none());
    }
    for msg in [
        json!({"jsonrpc": "2.0", "method": "session/update", "params": {}}),
        json!({"jsonrpc": "2.0", "id": "w-1", "result": {}}),
        json!("text"),
    ] {
        assert!(respond(&msg, &auto, false).is_none(), "{msg}");
    }
}

#[test]
fn the_ported_fixture_requests_follow_the_profile() {
    let auto = PermissionProfile::Autonomous;
    let f = fx();
    let r = &f["permission_requests"];
    // The TypeScript ask mode denied `shell` (kind execute); the autonomous
    // profile is today's `--auto`, which approves it.
    let reply = respond(&r["shell"], &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("selected", Some("once")));
    // A pacer-looking title does not matter; the kind decides.
    let reply = respond(&r["spoof"], &auto, false).unwrap();
    assert_eq!(outcome(&reply), ("selected", Some("reject")));
    // A numeric id is answered with the same numeric id.
    let reply = respond(&r["no_kind"], &auto, false).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(outcome(&reply), ("selected", Some("reject")));
}

// ---- decode and fold ----------------------------------------------------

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
    fn input(&mut self, msg: Value) -> &mut Self {
        self.push(Dir::In, msg)
    }
    fn out(&mut self, msg: Value) -> &mut Self {
        self.push(Dir::Out, msg)
    }
    fn fold(&self) -> (DriverState, Vec<AgentEvent>) {
        fold_journal(&self.0)
    }
    /// The handshake as the driver writes it, then the first prompt.
    fn opened(f: &Value) -> Self {
        let mut j = Self::default();
        j.input(rpc_request("w-1", "initialize", initialize_params()))
            .out(json!({"jsonrpc": "2.0", "id": "w-1", "result": f["initialize_result"]}))
            .input(rpc_request(
                "w-2",
                "session/new",
                session_params("/work", None),
            ))
            .out(json!({"jsonrpc": "2.0", "id": "w-2", "result": f["session_new_result"]}))
            .input(prompt_request("w-3", "ses_new_abc123", "the brief"));
        j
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

fn progress(events: &[AgentEvent], kind: ProgressKind) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Progress { kind: k } if *k == kind))
        .count()
}

#[test]
fn a_whole_recorded_turn_folds_to_text_usage_and_completion() {
    let f = fx();
    let mut j = Journal::opened(&f);
    for u in f["turn_updates"].as_array().unwrap() {
        j.out(u.clone());
    }
    j.out(json!({"jsonrpc": "2.0", "id": "w-3", "result": f["prompt_result"]}));
    let (st, events) = j.fold();
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionStarted { id, capabilities, .. }
            if id == "ses_new_abc123"
                && capabilities == &["acp".to_string(), "load_session".into()]
    )));
    assert_eq!(progress(&events, ProgressKind::Tool), 2);
    assert_eq!(progress(&events, ProgressKind::Plan), 1);
    assert_eq!(progress(&events, ProgressKind::Text), 2);
    assert_eq!(
        turn_end(&events),
        (TurnStatus::Completed, Some("answer to: do the task".into()))
    );
    assert_eq!(report(&st).as_deref(), Some("answer to: do the task"));
    // usage_update: partial, context window; the prompt result: partial too.
    let usages: Vec<_> = events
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
    assert_eq!(usages[0].0["context_used"], 1234);
    assert_eq!(usages[0].0["context_size"], 200000);
    assert_eq!(usages[0].1, Some(0.0042));
    assert_eq!(usages[1].0["input"], 120);
    assert_eq!(usages[1].0["output"], 7);
    assert_eq!(usages[1].0["total"], 127);
    assert!(usages.iter().all(|u| u.2 == Coverage::Partial));
    assert_eq!(USAGE_EXTRACTOR, "acp@1");
    // The agent's version and model are kept for the harness check.
    let fold = Fold::load(&mut st.clone());
    assert_eq!(fold.version.as_deref(), Some("OpenCode 2.2.3-fake"));
    assert_eq!(fold.turn, "ses_new_abc123");
}

#[test]
fn every_stop_reason_maps_to_a_turn_status() {
    let f = fx();
    let cases = [
        ("end_turn", TurnStatus::Completed),
        ("max_tokens", TurnStatus::MaxTokens),
        ("refusal", TurnStatus::Refused),
        ("cancelled", TurnStatus::Interrupted),
    ];
    for (reason, want) in cases {
        let mut j = Journal::opened(&f);
        j.out(json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": reason}}));
        assert_eq!(turn_end(&j.fold().1).0, want, "{reason}");
    }
    for (reason, category) in [
        (json!("max_turn_requests"), "max_turn_requests"),
        (json!("mystery"), "unknown_stop_reason"),
        (json!(null), "unknown_stop_reason"),
    ] {
        let mut j = Journal::opened(&f);
        j.out(json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": reason}}));
        match turn_end(&j.fold().1).0 {
            TurnStatus::Failed { category: c, .. } => assert_eq!(c, category),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_prompt_error_is_a_failure_with_the_text_in_the_detail_not_the_report() {
    let f = fx();
    let mut j = Journal::opened(&f);
    j.out(f["turn_updates"][3].clone())
        .out(json!({"jsonrpc": "2.0", "id": "w-3",
            "error": {"code": -32000, "message": "rate limit exceeded, retry later"}}));
    let (st, events) = j.fold();
    let (status, final_text) = turn_end(&events);
    assert_eq!(
        status,
        TurnStatus::Failed {
            category: "prompt_error".into(),
            text: "rate limit exceeded, retry later".into()
        }
    );
    // The report is the turn's own text; the error is not in it.
    assert_eq!(final_text.as_deref(), Some("answer to: "));
    assert_eq!(report(&st).as_deref(), Some("answer to: "));
}

#[test]
fn chunks_before_the_prompt_are_a_replay_and_are_ignored() {
    let f = fx();
    let mut j = Journal::default();
    j.input(rpc_request("w-1", "initialize", initialize_params()))
        .out(json!({"jsonrpc": "2.0", "id": "w-1", "result": f["initialize_result"]}))
        .input(rpc_request(
            "w-2",
            "session/load",
            session_params("/work", Some("ses_old")),
        ))
        .out(f["replay_chunk"].clone())
        .out(json!({"jsonrpc": "2.0", "id": "w-2", "result": f["session_load_result"]}))
        .input(prompt_request("w-3", "ses_old", "continue"))
        .out(f["turn_updates"][3].clone())
        .out(json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": "end_turn"}}));
    let (_, events) = j.fold();
    assert_eq!(progress(&events, ProgressKind::Text), 1);
    assert_eq!(turn_end(&events).1.as_deref(), Some("answer to: "));
    // A successful load is a session start that loaded; never "rehydrates".
    let caps = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::SessionStarted {
                id, capabilities, ..
            } => Some((id.clone(), capabilities.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(caps.0, "ses_old");
    assert!(caps.1.contains(&"session_loaded".to_string()));
    assert!(!caps.1.contains(&"rehydrates".to_string()));
}

#[test]
fn a_refused_load_starts_nothing_and_the_new_session_starts_the_session() {
    let f = fx();
    let mut j = Journal::default();
    j.input(rpc_request("w-1", "initialize", initialize_params()))
        .out(json!({"jsonrpc": "2.0", "id": "w-1", "result": f["initialize_result"]}))
        .input(rpc_request("w-2", "session/load", session_params("/work", Some("ses_gone"))))
        .out(json!({"jsonrpc": "2.0", "id": "w-2", "error": {"code": -32000, "message": "Session not found"}}))
        .input(rpc_request("w-3", "session/new", session_params("/work", None)))
        .out(json!({"jsonrpc": "2.0", "id": "w-3", "result": f["session_new_result"]}));
    let (st, events) = j.fold();
    let started: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::SessionStarted { .. }))
        .collect();
    assert_eq!(started.len(), 1);
    assert!(
        matches!(started[0], AgentEvent::SessionStarted { id, capabilities, .. }
        if id == "ses_new_abc123" && !capabilities.contains(&"session_loaded".to_string()))
    );
    assert_eq!(
        Fold::load(&mut st.clone()).session.as_deref(),
        Some("ses_new_abc123")
    );
}

#[test]
fn permission_requests_open_and_resolve_by_id() {
    let f = fx();
    let r = &f["permission_requests"];
    let mut j = Journal::opened(&f);
    j.out(r["shell"].clone())
        .out(r["no_kind"].clone())
        .input(json!({"jsonrpc": "2.0", "id": "perm_shell", "result": {"outcome": {"outcome": "selected", "optionId": "once"}}}));
    let (st, events) = j.fold();
    let opened: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Request { id, kind, summary } => {
                Some((id.0.clone(), *kind, summary.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        opened,
        [
            (
                json!("perm_shell"),
                RequestKind::Permission,
                "execute: shell".to_string()
            ),
            (
                json!(7),
                RequestKind::Permission,
                "unknown: mystery".to_string()
            ),
        ]
    );
    let resolved: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::RequestResolved { id } => Some(id.0.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(resolved, [json!("perm_shell")]);
    // The numeric request is still open; a response for a string "7" would
    // not close it.
    let fold = Fold::load(&mut st.clone());
    assert_eq!(fold.open.keys().collect::<Vec<_>>(), ["7"]);
    let mut j2 = Journal(j.0.clone());
    j2.input(json!({"jsonrpc": "2.0", "id": "7", "result": {}}));
    assert_eq!(
        Fold::load(&mut j2.fold().0).open.keys().collect::<Vec<_>>(),
        ["7"]
    );
}

#[test]
fn an_unknown_agent_request_is_recorded_as_drift_and_resolved() {
    let f = fx();
    let mut j = Journal::opened(&f);
    j.out(json!({"jsonrpc": "2.0", "id": 9, "method": "fs/read_text_file", "params": {"path": "/etc/hosts"}}))
        .input(json!({"jsonrpc": "2.0", "id": 9, "error": {"code": -32601, "message": "no"}}))
        .out(json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": "end_turn"}}));
    let (_, events) = j.fold();
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Request { summary, .. } if summary.starts_with("drift:")
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::RequestResolved { id } if id.0 == json!(9)))
    );
    assert_eq!(turn_end(&events).0, TurnStatus::Completed);
}

#[test]
fn a_cancel_marks_the_turn_interrupted_and_malformed_lines_are_counted() {
    let f = fx();
    let mut j = Journal::opened(&f);
    j.out(json!({"_raw": "not json"}))
        .out(json!("text"))
        .input(rpc_notification(
            "session/cancel",
            json!({"sessionId": "ses_new_abc123"}),
        ))
        .out(json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": "cancelled"}}));
    let (st, events) = j.fold();
    let fold = Fold::load(&mut st.clone());
    assert!(fold.interrupted);
    assert_eq!(fold.malformed, 2);
    assert_eq!(turn_end(&events).0, TurnStatus::Interrupted);
}

#[test]
fn the_fold_stays_small_and_survives_a_checkpoint_round_trip() {
    let f = fx();
    let mut j = Journal::opened(&f);
    for u in f["turn_updates"].as_array().unwrap() {
        j.out(u.clone());
    }
    let (st, _) = j.fold();
    assert!(st.0.to_string().len() < 4096, "{}", st.0);
    // Resume the fold from a JSON checkpoint and finish the turn.
    let checkpoint: DriverState = serde_json::from_str(&st.0.to_string())
        .map(DriverState)
        .unwrap();
    let rest = JournalLine {
        seq: 99,
        dir: Dir::Out,
        at: 99,
        msg: json!({"jsonrpc": "2.0", "id": "w-3", "result": f["prompt_result"]}),
    };
    let mut from_checkpoint = checkpoint;
    let a = decode::decode(&rest, &mut from_checkpoint);
    let mut whole = Journal(j.0.clone());
    whole.0.push(rest);
    let (st2, events2) = whole.fold();
    assert_eq!(turn_end(&a), turn_end(&events2));
    assert_eq!(from_checkpoint, st2);
}

#[test]
fn text_is_capped_per_turn() {
    let f = fx();
    let mut j = Journal::opened(&f);
    let big = "x".repeat(40_000);
    for _ in 0..3 {
        j.out(
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": big}}}}),
        );
    }
    let (st, _) = j.fold();
    assert!(Fold::load(&mut st.clone()).text.len() <= 64 * 1024);
}

// ---- the driver over a scripted channel ----------------------------------

type Script = Box<dyn FnMut(&Value) -> Vec<Value>>;

/// A channel whose agent answers each write from `script`; messages the
/// script returns are read in order.
struct Scripted {
    written: Vec<Value>,
    inbox: VecDeque<Value>,
    script: Script,
    ids: u32,
}

impl Scripted {
    fn new(script: impl FnMut(&Value) -> Vec<Value> + 'static) -> Self {
        Self {
            written: vec![],
            inbox: VecDeque::new(),
            script: Box::new(script),
            ids: 0,
        }
    }
    fn methods(&self) -> Vec<String> {
        self.written
            .iter()
            .filter_map(|m| m["method"].as_str().map(str::to_string))
            .collect()
    }
}

impl Channel for Scripted {
    fn write(&mut self, msg: &Value) -> Result<(), AdapterError> {
        self.written.push(msg.clone());
        let more = (self.script)(msg);
        self.inbox.extend(more);
        Ok(())
    }
    fn read(&mut self, _timeout: Duration) -> Result<Option<Value>, AdapterError> {
        match self.inbox.pop_front() {
            Some(m) => Ok(Some(m)),
            None => Err(AdapterError::Closed),
        }
    }
    fn next_id(&mut self) -> String {
        self.ids += 1;
        format!("w-{}", self.ids)
    }
}

/// A well-behaved agent: `load` says whether it offers `session/load`,
/// `refuse_load` makes the load fail.
fn agent(load: bool, refuse_load: bool, version: u64) -> impl FnMut(&Value) -> Vec<Value> {
    let f = fx();
    move |msg: &Value| {
        let id = msg["id"].clone();
        let reply = |result: Value| vec![json!({"jsonrpc": "2.0", "id": id, "result": result})];
        match msg["method"].as_str() {
            Some("initialize") => {
                let mut r = f["initialize_result"].clone();
                r["protocolVersion"] = version.into();
                r["agentCapabilities"]["loadSession"] = load.into();
                // An agent request in the middle of the handshake.
                let mut out = vec![f["permission_requests"]["shell"].clone()];
                out.extend(reply(r));
                out
            }
            Some("session/new") => reply(f["session_new_result"].clone()),
            Some("session/load") if refuse_load => vec![json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32000, "message": "Session not found"}})],
            Some("session/load") => reply(f["session_load_result"].clone()),
            _ => vec![],
        }
    }
}

fn open_with(
    spec: &LaunchSpec,
    agent: impl FnMut(&Value) -> Vec<Value> + 'static,
) -> (Result<SessionRef, AdapterError>, Scripted) {
    let mut ch = Scripted::new(agent);
    let r = AcpDriver::default().open(&mut ch, spec);
    (r, ch)
}

#[test]
fn open_initializes_without_fs_or_terminal_and_creates_a_session_without_mcp() {
    let spec = launch("grok", None, SessionSpec::New { id: None });
    let (r, ch) = open_with(&spec, agent(true, false, 1));
    assert_eq!(r.unwrap().id, "ses_new_abc123");
    assert_eq!(ch.methods()[..2], ["initialize", "session/new"]);
    let init = &ch.written[0]["params"];
    assert_eq!(init["protocolVersion"], 1);
    assert_eq!(init["clientCapabilities"]["terminal"], false);
    assert_eq!(init["clientCapabilities"]["fs"]["readTextFile"], false);
    assert_eq!(init["clientCapabilities"]["fs"]["writeTextFile"], false);
    let new = ch
        .written
        .iter()
        .find(|m| m["method"] == "session/new")
        .unwrap();
    assert_eq!(
        new["params"],
        json!({"cwd": "/work/repo", "mcpServers": []})
    );
    // The permission request that arrived mid-handshake was answered from
    // the profile (execute -> allow_once).
    let answer = ch.written.iter().find(|m| m["id"] == "perm_shell").unwrap();
    assert_eq!(outcome(answer), ("selected", Some("once")));
}

#[test]
fn resume_loads_the_session_when_the_agent_offers_it() {
    let spec = launch(
        "grok",
        None,
        SessionSpec::Resume {
            id: "ses_old".into(),
        },
    );
    let (r, ch) = open_with(&spec, agent(true, false, 1));
    assert_eq!(r.unwrap().id, "ses_old");
    assert!(!ch.methods().contains(&"session/new".to_string()));
    let load = ch
        .written
        .iter()
        .find(|m| m["method"] == "session/load")
        .unwrap();
    assert_eq!(
        load["params"],
        json!({"sessionId": "ses_old", "cwd": "/work/repo", "mcpServers": []})
    );
}

#[test]
fn resume_falls_back_to_a_new_session_when_load_is_unavailable_or_refused() {
    let spec = launch(
        "opencode",
        None,
        SessionSpec::Resume {
            id: "ses_old".into(),
        },
    );
    let (r, ch) = open_with(&spec, agent(false, false, 1));
    assert_eq!(r.unwrap().id, "ses_new_abc123");
    assert!(!ch.methods().contains(&"session/load".to_string()));
    let (r, ch) = open_with(&spec, agent(true, true, 1));
    assert_eq!(r.unwrap().id, "ses_new_abc123");
    assert_eq!(
        ch.methods()[..3],
        ["initialize", "session/load", "session/new"]
    );
}

#[test]
fn an_unsupported_protocol_version_or_a_refused_initialize_fails_the_handshake() {
    let spec = launch("grok", None, SessionSpec::New { id: None });
    let (r, ch) = open_with(&spec, agent(true, false, 2));
    let err = r.unwrap_err().to_string();
    assert!(err.contains("protocol version 2"), "{err}");
    assert!(!ch.methods().contains(&"session/new".to_string()));
    let (r, _) = open_with(&spec, |msg: &Value| {
        vec![json!({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -1, "message": "no"}})]
    });
    assert!(r.unwrap_err().to_string().contains("acp initialize: no"));
    // A session/new with no id.
    let (r, _) = open_with(&spec, |msg: &Value| match msg["method"].as_str() {
        Some("initialize") => vec![json!({"jsonrpc": "2.0", "id": msg["id"],
            "result": {"protocolVersion": 1}})],
        _ => vec![json!({"jsonrpc": "2.0", "id": msg["id"], "result": {}})],
    });
    assert!(r.is_err());
}

#[test]
fn open_needs_the_working_directory_in_argv() {
    let mut spec = launch("grok", None, SessionSpec::New { id: None });
    spec.argv = vec!["grok".into(), "agent".into(), "stdio".into()];
    let (r, _) = open_with(&spec, agent(true, false, 1));
    assert!(r.unwrap_err().to_string().contains("working directory"));
}

#[test]
fn the_model_is_set_through_a_session_config_option_and_checked() {
    let spec = launch(
        "opencode",
        Some("provider/model-1"),
        SessionSpec::New { id: None },
    );
    let d = AcpDriver::default();
    let f = fx();
    let mut ch = Scripted::new(move |msg: &Value| {
        vec![json!({"jsonrpc": "2.0", "id": msg["id"], "result": f["config_option_result"]})]
    });
    d.set_model(&mut ch, &spec, "ses", "provider/model-1")
        .unwrap();
    assert_eq!(
        ch.written[0]["params"],
        json!({"sessionId": "ses", "configId": "model", "value": "provider/model-1"})
    );
    let mut ch = Scripted::new(|msg: &Value| {
        vec![json!({"jsonrpc": "2.0", "id": msg["id"],
            "result": {"configOptions": [{"id": "model", "currentValue": "free-default"}]}})]
    });
    let err = d
        .set_model(&mut ch, &spec, "ses", "provider/model-1")
        .unwrap_err();
    assert!(err.to_string().contains("free-default"), "{err}");
}

#[test]
fn send_turn_writes_one_prompt_and_the_turn_ref_is_the_session() {
    let d = AcpDriver::default();
    let mut ch = Scripted::new(|_| vec![]);
    let turn = d
        .send_turn(
            &mut ch,
            &SessionRef { id: "ses_1".into() },
            &TurnInput {
                text: "do it".into(),
            },
        )
        .unwrap();
    assert_eq!(turn.id, "ses_1");
    assert_eq!(
        ch.written[0],
        json!({"jsonrpc": "2.0", "id": "w-1", "method": "session/prompt",
            "params": {"sessionId": "ses_1", "prompt": [{"type": "text", "text": "do it"}]}})
    );
}

#[test]
fn interrupt_sends_session_cancel_and_later_requests_are_cancelled() {
    let d = AcpDriver::default();
    let auto = PermissionProfile::Autonomous;
    let msg = perm(Some("edit"), std_options());
    assert_eq!(
        outcome(&d.respond_static(&msg, &auto).unwrap()),
        ("selected", Some("once"))
    );
    let mut ch = Scripted::new(|_| vec![]);
    d.interrupt(&mut ch, &TurnRef { id: "ses_1".into() })
        .unwrap();
    assert_eq!(
        ch.written,
        [json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "ses_1"}})]
    );
    assert_eq!(
        outcome(&d.respond_static(&msg, &auto).unwrap()),
        ("cancelled", None)
    );
    // No session yet: nothing to cancel, but requests are still cancelled.
    let d2 = AcpDriver::default();
    let mut ch = Scripted::new(|_| vec![]);
    d2.interrupt(&mut ch, &TurnRef::default()).unwrap();
    assert!(ch.written.is_empty());
    assert_eq!(
        outcome(&d2.respond_static(&msg, &auto).unwrap()),
        ("cancelled", None)
    );
}

#[test]
fn cancel_open_answers_every_open_request_cancelled_and_only_those() {
    let f = fx();
    let r = &f["permission_requests"];
    let mut j = Journal::opened(&f);
    j.out(r["shell"].clone())
        .out(r["no_kind"].clone())
        .out(json!({"jsonrpc": "2.0", "id": "d1", "method": "terminal/create", "params": {}}))
        .out(json!({"jsonrpc": "2.0", "id": "done", "method": "session/request_permission", "params": {}}))
        .input(json!({"jsonrpc": "2.0", "id": "done", "result": {}}));
    let (st, _) = j.fold();
    let d = AcpDriver::default();
    let mut ch = Scripted::new(|_| vec![]);
    assert_eq!(d.cancel_open(&mut ch, &st).unwrap(), 3);
    assert_eq!(ch.methods(), ["session/cancel"]);
    let replies: Vec<_> = ch
        .written
        .iter()
        .filter(|m| m.get("method").is_none())
        .collect();
    assert_eq!(replies.len(), 3);
    for reply in &replies {
        let id = &reply["id"];
        if id == "d1" {
            assert_eq!(reply["error"]["code"], -32601);
        } else {
            assert_eq!(outcome(reply), ("cancelled", None), "{reply}");
        }
        assert_ne!(id, "done", "an answered request is not answered twice");
    }
    let ids: Vec<_> = replies.iter().map(|r| r["id"].clone()).collect();
    assert!(
        ids.contains(&json!(7)),
        "a numeric id stays numeric: {ids:?}"
    );
}

#[test]
fn answer_never_selects_an_option() {
    let d = AcpDriver::default();
    let mut ch = Scripted::new(|_| vec![]);
    d.answer(
        &mut ch,
        &RequestId(json!("perm_1")),
        &Answer {
            value: json!({"outcome": {"outcome": "selected", "optionId": "always"}}),
        },
    )
    .unwrap();
    assert_eq!(
        ch.written[0],
        json!({"jsonrpc": "2.0", "id": "perm_1",
            "result": {"outcome": {"outcome": "cancelled"}}})
    );
    assert!(
        d.answer(
            &mut ch,
            &RequestId(json!({"a": 1})),
            &Answer { value: json!(1) }
        )
        .is_err()
    );
}

#[test]
fn the_registry_carries_the_acp_driver() {
    assert!(crate::registry().get(DRIVER_ID).is_some());
}

#[test]
fn f1_the_users_inline_config_survives_the_merge() {
    let user = r#"{"permission":{"bash":"deny"},"default_agent":"plan","model":"x/y","provider":{"p":{}}}"#;
    let merged: Value =
        serde_json::from_str(&merge_opencode_config(Some(user), Some("prov/m1")).unwrap()).unwrap();
    assert_eq!(merged["permission"], json!({"bash": "deny"}));
    assert_eq!(merged["provider"], json!({"p": {}}));
    assert_eq!(merged["default_agent"], "build");
    assert_eq!(merged["model"], "prov/m1");
    // Without a runner model the user's own model stays.
    let merged: Value =
        serde_json::from_str(&merge_opencode_config(Some(user), None).unwrap()).unwrap();
    assert_eq!(merged["model"], "x/y");
    for bad in ["[]", "\"s\"", "null", "{", "5"] {
        let err = merge_opencode_config(Some(bad), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("expected a JSON object"), "{bad}: {err}");
    }
    // Through launch: the account env carries the service's value, and a bad
    // one refuses the launch.
    let mut r = runner("opencode", Some("prov/m1"));
    r.account_env
        .insert(OPENCODE_CONFIG_ENV.into(), user.into());
    let spec = AcpDriver::default()
        .launch(&task("/work"), &r, &plan(SessionSpec::New { id: None }))
        .unwrap();
    let got: Value = serde_json::from_str(&spec.env[OPENCODE_CONFIG_ENV]).unwrap();
    assert_eq!(got["permission"], json!({"bash": "deny"}));
    r.account_env
        .insert(OPENCODE_CONFIG_ENV.into(), "[1]".into());
    assert!(
        AcpDriver::default()
            .launch(&task("/work"), &r, &plan(SessionSpec::New { id: None }))
            .is_err()
    );
}

#[test]
fn f2_any_end_after_a_cancel_is_interrupted() {
    let f = fx();
    let ends: [Value; 3] = [
        json!({"jsonrpc": "2.0", "id": "w-3", "error": {"code": -32603, "message": "aborted"}}),
        json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": "end_turn"}}),
        json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": "refusal"}}),
    ];
    for end in ends {
        let mut j = Journal::opened(&f);
        j.out(f["turn_updates"][3].clone())
            .input(rpc_notification(
                "session/cancel",
                json!({"sessionId": "ses_new_abc123"}),
            ))
            .out(end);
        let (st, events) = j.fold();
        assert_eq!(
            turn_end(&events),
            (TurnStatus::Interrupted, Some("answer to: ".into()))
        );
        assert_eq!(report(&st).as_deref(), Some("answer to: "));
    }
    // The flag does not leak into the next prompt.
    let mut j = Journal::opened(&f);
    j.input(rpc_notification(
        "session/cancel",
        json!({"sessionId": "s"}),
    ))
    .out(json!({"jsonrpc": "2.0", "id": "w-3", "result": {"stopReason": "cancelled"}}))
    .input(prompt_request("w-4", "ses_new_abc123", "again"))
    .out(json!({"jsonrpc": "2.0", "id": "w-4", "result": {"stopReason": "end_turn"}}));
    assert_eq!(turn_end(&j.fold().1).0, TurnStatus::Completed);
}

#[test]
fn f6_summaries_drop_control_characters_and_odd_ids_get_an_error() {
    let f = fx();
    let mut msg = f["permission_requests"]["shell"].clone();
    msg["params"]["toolCall"]["title"] = json!("rm\u{1b}[31m -rf\n/\u{0}");
    let mut j = Journal::opened(&f);
    j.out(msg)
        .out(json!({"jsonrpc": "2.0", "id": 4, "method": "fs\u{1b}[2J/x", "params": {}}));
    let summaries: Vec<String> = j
        .fold()
        .1
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Request { summary, .. } => Some(summary.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(summaries.len(), 2);
    for s in &summaries {
        assert!(!s.chars().any(char::is_control), "{s:?}");
    }
    let auto = PermissionProfile::Autonomous;
    for id in [json!(null), json!(1.5), json!({"a": 1})] {
        let reply = respond(
            &json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {}}),
            &auto,
            false,
        )
        .unwrap();
        assert_eq!(reply["error"]["code"], -32600, "{id}");
        assert_eq!(reply["id"], id);
    }
    // A notification has no id key and gets nothing.
    assert!(respond(&json!({"method": "x"}), &auto, false).is_none());
}

#[test]
fn f8_the_cursor_message_is_pinned_to_the_text_s1_6_uses() {
    // S1.6 (`routing/src/support.rs`, another branch) pins the same literal
    // in `CURSOR_UNVERIFIED`; the join compares them.
    assert_eq!(CURSOR_EXCLUDED, "cursor ACP not verified in this build");
}
