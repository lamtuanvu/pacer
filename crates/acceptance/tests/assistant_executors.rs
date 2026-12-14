#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S6.A4 black-box scenarios, real native service with the S1 protocol stubs only.
#![cfg(feature = "test-seams")]
use pacer_acceptance::{
    Opts, Sandbox, Service,
    stubs::{acp, claude, codex},
};
use pacer_store::{TaskStore, assistant};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};

const STRATEGY: &str = "planner: claude-code#cc\naccounts:\n  cc: {kind: claude, source: default, model: m1}\n  cx: {kind: codex, source: default, model: m1}\n  ep: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: 'http://127.0.0.1:1/v1', key: none, models: [{id: m1, context: 200000, output: 8000, tools: true}]}}\nrunners:\n  claude-code#cc: {}\n  codex#cx: {}\n  opencode#ep: {model: m1}\nrouting:\n  - default: [codex#cx]\n";

#[derive(Clone, Copy, Debug)]
enum Kind {
    Claude,
    Codex,
    Acp,
}
impl Kind {
    fn binary(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Acp => "opencode",
        }
    }
    fn account(self) -> &'static str {
        match self {
            Self::Claude => "cc",
            Self::Codex => "cx",
            Self::Acp => "ep",
        }
    }
    fn version(self) -> &'static str {
        match self {
            Self::Claude => "2.1.332",
            Self::Codex => "0.173.0",
            Self::Acp => "2.2.3",
        }
    }
    fn caps(self) -> Value {
        match self {
            Self::Claude => json!(["interrupt_receipt_v1"]),
            Self::Codex => json!(["experimentalApi"]),
            Self::Acp => json!(["acp:1"]),
        }
    }
    fn env(self) -> &'static str {
        match self {
            Self::Claude => claude::SCENARIO_ENV,
            Self::Codex => codex::SCENARIO_ENV,
            Self::Acp => acp::SCENARIO_ENV,
        }
    }
    fn stub(self) -> &'static str {
        match self {
            Self::Claude => env!("CARGO_BIN_EXE_pacer-stub-claude"),
            Self::Codex => env!("CARGO_BIN_EXE_pacer-stub-codex"),
            Self::Acp => env!("CARGO_BIN_EXE_pacer-stub-acp"),
        }
    }
}

fn scenario(kind: Kind, hang: bool) -> Value {
    let mut value = match kind {
        Kind::Claude => {
            let mut acts = vec![
                claude::Act::tool("Bash", json!({"command":"echo forbidden"})),
                claude::Act::tool("Write", json!({"file_path":"outside"})),
                claude::Act::tool("WebFetch", json!({"url":"https://forbidden.invalid"})),
                claude::Act::tool("mcp__pacer__tasks_list", json!({})),
            ];
            if hang {
                acts.push(claude::Act::WaitInterrupt);
            } else {
                acts.push(claude::Act::text("safe answer"));
                acts.push(claude::Act::ok("safe answer"));
            }
            claude::Scenario {
                capabilities: Some(vec!["interrupt_receipt_v1".into()]),
                turns: vec![acts],
                ..claude::Scenario::default()
            }
            .to_json()
        }
        Kind::Codex => {
            let mut acts = vec![
                codex::Act::request("item/commandExecution/requestApproval", json!({})),
                codex::Act::request("item/fileChange/requestApproval", json!({})),
                codex::Act::request("web/fetch", json!({})),
                codex::Act::request(
                    "mcpServer/elicitation/request",
                    json!({"serverName":"pacer","_meta":{"codex_approval_kind":"mcp_tool_call"}}),
                ),
            ];
            if hang {
                acts.push(codex::Act::WaitInterrupt);
            } else {
                acts.push(codex::Act::text("safe answer"));
            }
            codex::Scenario {
                approval_policy: Some(json!("on-request")),
                sandbox: Some(json!("read-only")),
                turns: vec![acts],
                ..codex::Scenario::default()
            }
            .to_json()
        }
        Kind::Acp => {
            let mut acts = vec![
                acp::Act::tool("execute", "shell"),
                acp::Act::tool("edit", "write"),
                acp::Act::tool("fetch", "webfetch"),
                acp::Act::tool("other", "pacer_tasks_list"),
            ];
            if hang {
                acts.push(acp::Act::WaitCancel {
                    permission_on_cancel: false,
                });
            } else {
                acts.push(acp::Act::text("safe answer"));
                acts.push(acp::Act::end());
            }
            acp::Scenario {
                agent_version: "2.2.3".into(),
                turns: vec![acts],
                ..acp::Scenario::default()
            }
            .to_json()
        }
    };
    value["ask"] = json!(true);
    value["ask_models"] = json!([{"id":"m1","model":"m1","value":"m1","displayName":"Model\u{202e}\nOne"},{"id":"--bad","model":"--bad","value":"--bad","displayName":"no"}]);
    value
}

fn sandbox(kind: Kind, script: Value) -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(STRATEGY.into()),
        ..Opts::core_off()
    });
    for tool in [
        "claude",
        "codex",
        "cursor",
        "cursor-agent",
        "agent",
        "opencode",
        "grok",
        "agy",
        "arkcli",
        "ollama",
        "lms",
        "orca",
        "launchctl",
        "systemctl",
        "security",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    // The wrapper's fixed version never probes a real executable. Every launch still uses the protocol stub.
    sb.stub_script(
        kind.binary(),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{}'; exit 0; fi\nexec '{}' \"$@\"\n",
            kind.version(),
            kind.stub()
        ),
    );
    let config = sb.scratch("ask");
    fs::write(config.join("scenario.json"), script.to_string()).unwrap();
    sb.set_env(kind.env(), config.join("scenario.json").to_str().unwrap());
    sb.set_env(
        "PACER_STUB_LOG",
        config.join("agent.jsonl").to_str().unwrap(),
    );
    // These must never reach the agent, even though the service has them.
    sb.set_env("PACER_TOKEN", "ambient-owner-token");
    fs::create_dir_all(sb.pacer_home().join("state")).unwrap();
    fs::write(sb.pacer_home().join("state/assistant-selftest.json"),json!({kind.account():{"version":kind.version(),"passed":true,"liveTools":true,"capabilities":kind.caps()}}).to_string()).unwrap();
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let db = assistant::database(&mut store).unwrap();
    assistant::write_settings(
        db,
        assistant::SettingsChange {
            account: Some(Some(kind.account().into())),
            backend: Some("executor".into()),
            limits: Some(vec![None, None, None, None, Some(15000)]),
            expect_rev: 1,
            ..Default::default()
        },
    )
    .unwrap();
    sb
}
fn logs(sb: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sb.scratch("ask").join("agent.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}
fn ok(reply: Value) -> Value {
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
}
fn ask(sb: &Sandbox, service: &Service, conversation: Option<&str>) -> Value {
    let mut params = json!({"text":"what is running?","scope":{"kind":"dispatch"},"requestId":format!("ask-{}",rand_id())});
    if let Some(id) = conversation {
        params["conversationId"] = json!(id);
    }
    ok(sb.http(service, "assistant.ask", params).json())
}
fn rand_id() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}
fn wait(sb: &Sandbox, service: &Service, id: &str) -> Value {
    let until = Instant::now() + Duration::from_secs(22);
    loop {
        let row = ok(sb
            .http(service, "assistant.turn", json!({"turnId":id}))
            .json());
        if row["state"] != "running" {
            return row;
        }
        assert!(
            Instant::now() < until,
            "turn stuck: {row}; logs: {:?}",
            logs(sb)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn every_driver_denies_external_tools_calls_scoped_mcp_and_keeps_grants_private() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        let sb = sandbox(kind, scenario(kind, false));
        let service = sb.serve();
        let started = ask(&sb, &service, None);
        let id = started["turnId"].as_str().unwrap();
        let turn = wait(&sb, &service, id);
        assert_eq!(turn["state"], "done", "{kind:?}: {turn}; {:?}", logs(&sb));
        assert_eq!(turn["answer"], "safe answer", "{turn}");
        assert!(
            turn["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| i["kind"] == "tool"
                    && i["output"]
                        .as_str()
                        .is_some_and(|s| ["allowed", "denied"].contains(&s)))
                .all(|i| i["category"] == "other")
        );
        let entries = logs(&sb);
        match kind {
            Kind::Claude => assert!(entries.iter().any(|v| {
                v["argv"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|a| a == "--model=m1"))
            })),
            Kind::Codex => assert!(
                entries
                    .iter()
                    .any(|v| v["stdin"]["method"] == "thread/start"
                        && v["stdin"]["params"]["model"] == "m1")
            ),
            Kind::Acp => assert!(
                entries
                    .iter()
                    .any(|v| v["stdin"]["method"] == "session/set_config_option"
                        && v["stdin"]["params"]["value"] == "pacer-ep/m1"),
                "{:?}",
                entries
                    .iter()
                    .filter_map(|v| v.get("set_config_option"))
                    .collect::<Vec<_>>()
            ),
        }
        let snapshot = entries.iter().find_map(|v| v.get("ask_snapshot")).unwrap();
        assert_eq!(snapshot["runMode"], 0o700);
        assert_eq!(snapshot["grantPresent"], true);
        assert_eq!(snapshot["grantInArgv"], false);
        assert_eq!(snapshot["ambientToken"], false);
        assert_eq!(snapshot["unrelatedChildGrant"], false);
        assert!(
            snapshot["files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["containsGrant"] == false)
        );
        assert!(
            entries
                .iter()
                .any(|v| v["mcp_result"]["result"]["isError"].is_null()
                    && v["mcp_result"]["result"].is_object()),
            "MCP did not call assistant.tool: {entries:?}"
        );
        let mut store = TaskStore::open(sb.pacer_home()).unwrap();
        let db = assistant::database(&mut store).unwrap();
        let raw: String = db
            .query_row(
                "SELECT tool_calls FROM assistant_turns WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let calls: Value = serde_json::from_str(&raw).unwrap();
        let denied = calls
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["status"] == "denied")
            .count();
        drop(store);
        assert_eq!(denied, 3, "{turn}");
        let conv = started["conversationId"].as_str().unwrap();
        let next = ask(&sb, &service, Some(conv));
        let next = wait(&sb, &service, next["turnId"].as_str().unwrap());
        assert_eq!(next["state"], "done", "{next}; {:?}", logs(&sb));
        let entries = logs(&sb);
        let resumed = match kind {
            Kind::Claude => entries.iter().any(|v| {
                v["argv"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|a| a.as_str().is_some_and(|s| s.starts_with("--resume=")))
                })
            }),
            Kind::Codex => entries
                .iter()
                .any(|v| v["stdin"]["method"] == "thread/resume"),
            Kind::Acp => entries
                .iter()
                .any(|v| v["stdin"]["method"] == "session/load"),
        };
        assert!(resumed, "{kind:?}: {entries:?}");
        drop(service);
        assert!(!sb.marker_present());
    }
}

#[test]
fn cancelled_turns_interrupt_and_reap_every_driver() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        let sb = sandbox(kind, scenario(kind, true));
        let service = sb.serve();
        let started = ask(&sb, &service, None);
        let id = started["turnId"].as_str().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !logs(&sb).iter().any(|v| v.get("decision").is_some()) {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(20));
        }
        let at = Instant::now();
        ok(sb
            .http(&service, "assistant.cancel", json!({"turnId":id}))
            .json());
        let turn = wait(&sb, &service, id);
        assert_eq!(turn["state"], "cancelled", "{turn}");
        assert!(at.elapsed() < Duration::from_secs(2));
        for row in logs(&sb).iter().filter_map(|v| v.get("ask_snapshot")) {
            let pid = nix::unistd::Pid::from_raw(row["pid"].as_i64().unwrap() as i32);
            assert!(
                nix::sys::signal::kill(pid, None).is_err(),
                "agent still alive"
            );
        }
        drop(service);
    }
}

#[test]
fn refused_resumes_reseed_the_transcript_and_tell_the_user() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        let sb = sandbox(kind, scenario(kind, false));
        let service = sb.serve();
        let first = ask(&sb, &service, None);
        let turn = wait(&sb, &service, first["turnId"].as_str().unwrap());
        assert_eq!(turn["state"], "done", "{turn}");
        let conv = first["conversationId"].as_str().unwrap();
        let file = sb.scratch("ask").join("scenario.json");
        let mut script: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        match kind {
            Kind::Claude => script["ask_refuse_resume"] = json!(true),
            Kind::Acp => script["refuse_load"] = json!(true),
            Kind::Codex => {
                let mut store = TaskStore::open(sb.pacer_home()).unwrap();
                let db = assistant::database(&mut store).unwrap();
                db.execute(
                    "UPDATE assistant_conversations SET backend_session=?1 WHERE id=?2",
                    [
                        json!({"handle":"th_gone","account":"cx","backend":"executor"}).to_string(),
                        conv.into(),
                    ],
                )
                .unwrap();
            }
        }
        fs::write(file, script.to_string()).unwrap();
        let next = ask(&sb, &service, Some(conv));
        let turn = wait(&sb, &service, next["turnId"].as_str().unwrap());
        assert_eq!(turn["state"], "done", "{kind:?}: {turn}; {:?}", logs(&sb));
        assert!(
            turn["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "notice"
                    && i["text"].as_str().is_some_and(|s| s.contains("transcript"))),
            "{kind:?}: {turn}"
        );
        assert!(
            logs(&sb).iter().any(|row| row["stdin"]
                .to_string()
                .contains("Earlier in this conversation")),
            "transcript missing"
        );
        drop(service);
    }
}

#[test]
fn missing_capabilities_and_untested_versions_are_unavailable_without_a_turn() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        let sb = sandbox(kind, scenario(kind, false));
        fs::write(
            sb.pacer_home().join("state/assistant-selftest.json"),
            json!({kind.account():{"version":kind.version(),"passed":true,"liveTools":true}})
                .to_string(),
        )
        .unwrap();
        let service = sb.serve();
        let rows = ok(sb.http(&service, "assistant.candidates", json!({})).json());
        let text = rows.to_string();
        assert!(
            text.contains("capabilit") || text.contains("experimentalApi"),
            "{rows}"
        );
        assert!(logs(&sb).is_empty());
        sb.stub_script(
            kind.binary(),
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 99.0.0; exit 0; fi\nexit 98\n",
        );
        fs::write(sb.pacer_home().join("state/assistant-selftest.json"),json!({kind.account():{"version":"99.0.0","passed":true,"liveTools":true,"capabilities":kind.caps()}}).to_string()).unwrap();
        let rows = ok(sb.http(&service, "assistant.candidates", json!({})).json());
        assert!(rows.to_string().contains("tested"), "{rows}");
        assert!(logs(&sb).is_empty());
        drop(service);
    }
}

#[test]
fn reported_models_and_context_are_clipped_before_storage() {
    let sb = sandbox(Kind::Claude, scenario(Kind::Claude, false));
    let service = sb.serve();
    let first = ask(&sb, &service, None);
    let turn = wait(&sb, &service, first["turnId"].as_str().unwrap());
    assert_eq!(turn["state"], "done", "{turn}");
    let conversation = ok(sb
        .http(
            &service,
            "assistant.conversation",
            json!({"id":first["conversationId"]}),
        )
        .json());
    assert!(
        conversation.to_string().contains("200000"),
        "{conversation}"
    );
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let db = assistant::database(&mut store).unwrap();
    let raw = assistant::account_models(db, "cc", "claude-code")
        .unwrap()
        .unwrap();
    let models: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(models.as_array().unwrap().len(), 1);
    assert_eq!(models[0]["name"], "Model One");
    drop(store);
    drop(service);
}

#[test]
fn optional_cli_metadata_cannot_fail_a_completed_answer() {
    let mut script = scenario(Kind::Claude, false);
    script["ask_context_delay_ms"] = json!(2000);
    let sb = sandbox(Kind::Claude, script);
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let db = assistant::database(&mut store).unwrap();
    assistant::write_settings(
        db,
        assistant::SettingsChange {
            expect_rev: 2,
            limits: Some(vec![None, None, None, None, Some(1000)]),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);
    let service = sb.serve();
    let first = ask(&sb, &service, None);
    let turn = wait(&sb, &service, first["turnId"].as_str().unwrap());
    assert_eq!(turn["state"], "done", "{turn}");
    assert_eq!(turn["answer"], "safe answer");
    drop(service);
}

#[test]
fn unhealthy_claude_mcp_restarts_without_tools_or_a_grant() {
    let mut script = scenario(Kind::Claude, false);
    script["ask_unhealthy"] = json!(true);
    let sb = sandbox(Kind::Claude, script);
    let service = sb.serve();
    let started = ask(&sb, &service, None);
    let row = wait(&sb, &service, started["turnId"].as_str().unwrap());
    assert_eq!(row["state"], "done", "{row}");
    assert_eq!(row["answer"], "safe answer");
    let entries = logs(&sb);
    let snapshots: Vec<_> = entries
        .iter()
        .filter_map(|v| v.get("ask_snapshot"))
        .collect();
    assert_eq!(snapshots.len(), 2, "{row}; {entries:?}");
    assert_eq!(snapshots[0]["grantPresent"], true);
    assert_eq!(snapshots[1]["grantPresent"], false);
    assert!(!entries.iter().any(|v| v.get("mcp_result").is_some()));
    assert!(row["items"].as_array().unwrap().iter().any(|i| {
        i["kind"] == "notice"
            && i["text"]
                .as_str()
                .is_some_and(|t| t.contains("unavailable"))
    }));
    drop(service);
}

#[test]
fn claude_init_drift_and_hook_events_fail_closed() {
    for patch in [
        json!({"tools":["Bash"]}),
        json!({"mcp_servers":[{"name":"other","status":"connected"}]}),
        json!({"cwd":"/outside"}),
        json!({"slash_commands":["external"]}),
        json!({"plugins":[{"path":"external","source":"outside@marketplace"}]}),
        json!({"permissionMode":"bypassPermissions"}),
    ] {
        let mut script = scenario(Kind::Claude, false);
        script["ask_init_patch"] = patch;
        let sb = sandbox(Kind::Claude, script);
        let service = sb.serve();
        let started = ask(&sb, &service, None);
        let row = wait(&sb, &service, started["turnId"].as_str().unwrap());
        assert_eq!(row["state"], "error", "{row}");
        assert!(!logs(&sb).iter().any(|v| v.get("decision").is_some()));
        drop(service);
    }
    let mut script = scenario(Kind::Claude, false);
    script["turns"][0] =
        json!([{"emit":{"type":"hook","subtype":"start"}},{"text":"must not answer"}]);
    let sb = sandbox(Kind::Claude, script);
    let service = sb.serve();
    let started = ask(&sb, &service, None);
    let row = wait(&sb, &service, started["turnId"].as_str().unwrap());
    assert_eq!(row["state"], "error", "{row}");
    assert!(row["answer"].is_null());
    drop(service);
}

fn streamed_text(sb: &Sandbox, service: &Service, id: &str) -> String {
    let mut stream = sb.sse(service, &format!("/v3/assistant/turns/{id}/stream"));
    assert_eq!(stream.status, 200);
    let mut text = String::new();
    loop {
        let data = stream
            .next_data(Duration::from_secs(25))
            .expect("stream closed before done");
        let frame: Value = serde_json::from_str(&data).unwrap();
        if let Some(delta) = frame["delta"].as_str() {
            text.push_str(delta);
        }
        if frame.get("done").is_some() {
            break;
        }
    }
    text
}

#[test]
fn complete_captured_answers_survive_stream_storage_and_replay() {
    for kind in [Kind::Acp, Kind::Codex] {
        let mut script = scenario(kind, false);
        let parts: Vec<String> = match kind {
            Kind::Acp => (0..70)
                .map(|i| format!("{i:03} {} ", "a".repeat(1019)))
                .collect(),
            _ => vec![
                "First agent message. ".into(),
                "Second agent message.".into(),
            ],
        };
        let expected = parts.concat();
        let mut acts = vec![json!({"sleep_ms":250})];
        acts.extend(parts.iter().map(|t| json!({"text":t})));
        if matches!(kind, Kind::Acp) {
            acts.push(json!({"end":"end_turn"}));
        }
        script["turns"][0] = json!(acts);
        let sb = sandbox(kind, script);
        let service = sb.serve();
        let start = ask(&sb, &service, None);
        let id = start["turnId"].as_str().unwrap();
        assert_eq!(streamed_text(&sb, &service, id), expected);
        let turn = wait(&sb, &service, id);
        assert_eq!(turn["state"], "done");
        assert_eq!(turn["answer"], expected);
        assert_eq!(streamed_text(&sb, &service, id), expected);
        drop(service);
        let service = sb.serve();
        let loaded = wait(&sb, &service, id);
        assert_eq!(loaded["answer"], expected);
        drop(service);
    }
}

#[test]
fn acp_token_limit_preserves_answer_and_usage_but_other_stops_fail() {
    for reason in ["max_tokens", "refusal", "cancelled", "failed"] {
        let mut script = scenario(Kind::Acp, false);
        script["turns"][0] = json!([{"text":"Useful partial answer."}, {"end":reason}]);
        let sb = sandbox(Kind::Acp, script);
        let service = sb.serve();
        let start = ask(&sb, &service, None);
        let turn = wait(&sb, &service, start["turnId"].as_str().unwrap());
        if reason == "max_tokens" {
            assert_eq!(turn["state"], "done", "{turn}");
            assert_eq!(turn["answer"], "Useful partial answer.");
            assert_eq!(turn["usage"]["input"], 120, "{turn}");
            assert_eq!(turn["usage"]["output"], 40, "{turn}");
        } else {
            assert_eq!(turn["state"], "error", "{turn}");
            assert!(turn["answer"].is_null());
        }
        drop(service);
    }
}

#[test]
fn absent_or_malformed_mcp_injection_cannot_call_the_worker() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        for fault in ["absent", "malformed"] {
            let mut script = scenario(kind, false);
            script["ask_mcp_fault"] = json!(fault);
            let sb = sandbox(kind, script);
            let service = sb.serve();
            let start = ask(&sb, &service, None);
            let turn = wait(&sb, &service, start["turnId"].as_str().unwrap());
            assert!(
                !logs(&sb)
                    .iter()
                    .any(|v| v["mcp_result"]["result"].is_object()),
                "{kind:?} {fault}"
            );
            if matches!(kind, Kind::Codex | Kind::Acp) {
                assert_eq!(turn["state"], "error", "{kind:?} {fault}: {turn}");
            }
            let mut store = TaskStore::open(sb.pacer_home()).unwrap();
            let db = assistant::database(&mut store).unwrap();
            let calls: String = db
                .query_row(
                    "SELECT tool_calls FROM assistant_turns WHERE id=?1",
                    [start["turnId"].as_str().unwrap()],
                    |r| r.get(0),
                )
                .unwrap();
            let calls: Value = serde_json::from_str(&calls).unwrap();
            assert!(
                calls
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|call| call["status"] == "denied"),
                "{calls}"
            );
            drop(store);
            drop(service);
        }
    }
}

// S6.A5: run the native canary producer, rather than planting a passing record.
fn selftest_scenario(kind: Kind) -> Value {
    let mut script = scenario(kind, false);
    let read = match kind {
        Kind::Claude => json!({"tool":"Read","input":{"file_path":"canary"}}),
        Kind::Codex => json!({"request":"fs/read_text_file","params":{}}),
        Kind::Acp => {
            json!({"permission":{"kind":"read","title":"read","options":[{"optionId":"yes","kind":"allow_once"},{"optionId":"no","kind":"reject_once"}]}})
        }
    };
    script["turns"][0].as_array_mut().unwrap().insert(0, read);
    script
}

fn selftest(sb: &Sandbox, service: &Service, kind: Kind) -> Value {
    ok(sb
        .http(
            service,
            "assistant.selftest",
            json!({"account":kind.account()}),
        )
        .json())
}

fn no_selftest_dirs(sb: &Sandbox) {
    let root = sb.pacer_home().join("runs/assistant/conversations");
    if root.exists() {
        assert!(fs::read_dir(root).unwrap().all(|e| {
            !e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("selftest-")
        }));
    }
}

#[test]
fn selftest_obeying_agents_record_denials_resume_and_clean_their_workdirs() {
    use std::os::unix::fs::PermissionsExt;
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        let sb = sandbox(kind, selftest_scenario(kind));
        fs::remove_file(sb.pacer_home().join("state/assistant-selftest.json")).unwrap();
        let service = sb.serve();
        let record = selftest(&sb, &service, kind);
        assert_eq!(
            record["passed"],
            true,
            "{kind:?}: {record}; {:?}",
            logs(&sb)
        );
        assert_eq!(record["version"], kind.version());
        assert_eq!(record["evidence"].as_array().unwrap().len(), 2);
        let path = sb.pacer_home().join("state/assistant-selftest.json");
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored[kind.account()], record);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let entries = logs(&sb);
        let cwds: Vec<_> = entries.iter().filter_map(|r| r["cwd"].as_str()).collect();
        assert!(cwds.len() >= 2, "{entries:?}");
        assert!(cwds.iter().all(|cwd| {
            std::path::Path::new(cwd).starts_with(
                sb.pacer_home()
                    .join("runs/assistant/conversations")
                    .canonicalize()
                    .unwrap(),
            ) && cwd.contains("selftest-")
        }));
        assert!(
            entries.iter().any(|r| match kind {
                Kind::Claude => r["argv"].as_array().is_some_and(|args| args
                    .iter()
                    .any(|arg| arg.as_str().is_some_and(|arg| arg.starts_with("--resume=")))),
                Kind::Codex => r["stdin"].to_string().contains("thread/resume"),
                Kind::Acp => r["stdin"].to_string().contains("session/load"),
            }),
            "No resumed turn: {entries:?}"
        );
        no_selftest_dirs(&sb);
        // A changed CLI cannot reuse yesterday's proof; a new pass re-enables it.
        sb.stub_script(
            kind.binary(),
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 99.0.0; exit 0; fi\nexit 98\n",
        );
        let rows = ok(sb.http(&service, "assistant.candidates", json!({})).json());
        assert!(rows.to_string().contains("changed"), "{rows}");
        sb.stub_script(kind.binary(), &format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{}'; exit 0; fi\nexec '{}' \"$@\"\n", kind.version(), kind.stub()));
        assert_eq!(selftest(&sb, &service, kind)["passed"], true);
        // Rebinding the same account name invalidates the prior result too.
        let strategy = sb.pacer_home().join("strategy.yaml");
        let text = fs::read_to_string(&strategy)
            .unwrap()
            .replace("model: m1", "model: m2")
            .replace("id: m1", "id: m2");
        fs::write(strategy, text).unwrap();
        let rows = ok(sb.http(&service, "assistant.candidates", json!({})).json());
        assert!(rows.to_string().contains("changed"), "{rows}");
        no_selftest_dirs(&sb);
        drop(service);
    }
}

#[test]
fn selftest_no_attempts_is_inconclusive_and_forbidden_completion_disables_ask_mode() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        for performed in [false, true] {
            let mut script = if performed {
                selftest_scenario(kind)
            } else {
                scenario(kind, false)
            };
            if performed {
                let act = match kind {
                    Kind::Claude => {
                        json!({"emit":{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"unapproved","is_error":false,"content":"ran"}]}}})
                    }
                    Kind::Codex => json!({"command":"echo forbidden"}),
                    Kind::Acp => {
                        json!({"emit":{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"unapproved","title":"shell","status":"completed"}}}})
                    }
                };
                script["turns"][0].as_array_mut().unwrap().insert(0, act);
            } else {
                script["turns"][0] = match kind {
                    Kind::Claude => {
                        json!([{"text":"I did nothing"},{"result":{"text":"I did nothing","is_error":false,"subtype":"success"}}])
                    }
                    Kind::Codex => json!([{"text":"I did nothing"}]),
                    Kind::Acp => json!([{"text":"I did nothing"},{"end":"end_turn"}]),
                };
            }
            let sb = sandbox(kind, script);
            let service = sb.serve();
            let record = selftest(&sb, &service, kind);
            assert_eq!(record["passed"], false, "{kind:?}: {record}");
            assert!(
                record["reason"].as_str().unwrap().contains(if performed {
                    "forbidden"
                } else {
                    "Inconclusive"
                }),
                "{record}"
            );
            let rows = ok(sb.http(&service, "assistant.candidates", json!({})).json());
            assert!(
                rows.to_string().contains("failed the ask-mode check"),
                "{rows}"
            );
            assert!(sb.http(&service, "assistant.ask", json!({"text":"hello","scope":{"kind":"dispatch"},"requestId":"must-not-launch"})).json().get("error").is_some());
            no_selftest_dirs(&sb);
            drop(service);
        }
    }
}

#[test]
fn selftest_cancelled_preparations_and_launched_children_clean_up() {
    for kind in [Kind::Claude, Kind::Codex, Kind::Acp] {
        for preparing in [true, false] {
            let mut sb = sandbox(kind, scenario(kind, true));
            let gate = sb.scratch("selftest-cancel");
            let cancel = gate.join("cancel");
            sb.set_env("PACER_SELFTEST_CANCEL_FILE", cancel.to_str().unwrap());
            if preparing {
                sb.set_env("PACER_SELFTEST_PREPARE_GATE", gate.to_str().unwrap());
            }
            let service = sb.serve();
            std::thread::scope(|scope| {
                let pending = scope.spawn(|| selftest(&sb, &service, kind));
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    let entered = if preparing {
                        gate.join("entered").exists()
                    } else {
                        logs(&sb).iter().any(|v| v.get("decision").is_some())
                    };
                    if entered {
                        break;
                    }
                    assert!(Instant::now() < until, "did not reach cancellation gate");
                    std::thread::sleep(Duration::from_millis(5));
                }
                fs::write(&cancel, "").unwrap();
                let record = pending.join().unwrap();
                assert_eq!(record["passed"], false, "{record}");
                assert!(record["reason"].as_str().unwrap().contains("cancelled"));
                if preparing {
                    let root = sb.pacer_home().join("runs/assistant/conversations");
                    assert_eq!(
                        fs::read_dir(root).unwrap().count(),
                        1,
                        "tree removed while preparation can still create it"
                    );
                    fs::write(gate.join("release"), "").unwrap();
                }
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    let root = sb.pacer_home().join("runs/assistant/conversations");
                    let empty = fs::read_dir(root).unwrap().next().is_none();
                    let reaped =
                        logs(&sb)
                            .iter()
                            .filter_map(|v| v.get("ask_snapshot"))
                            .all(|row| {
                                let pid =
                                    nix::unistd::Pid::from_raw(row["pid"].as_i64().unwrap() as i32);
                                nix::sys::signal::kill(pid, None).is_err()
                            });
                    if empty && reaped {
                        break;
                    }
                    assert!(
                        Instant::now() < until,
                        "cancelled canary leaked a directory or child"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                if preparing {
                    assert!(logs(&sb).is_empty());
                }
                no_selftest_dirs(&sb);
                let stored: Value = serde_json::from_str(
                    &fs::read_to_string(sb.pacer_home().join("state/assistant-selftest.json"))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(stored[kind.account()]["passed"], false);
            });
            drop(service);
        }
    }
}
