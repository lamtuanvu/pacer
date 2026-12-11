//! S6.A3 scenarios: the native turn engine and the built-in `pacer` backend, with `PACER_CORE=off`.
//!
//! The model is a fake OpenAI-compatible server inside the test, on 127.0.0.1; no real model API, agent CLI,
//! Keychain or service manager is ever reached. Every scenario runs in a temporary `HOME` and `PACER_HOME`, with
//! recording stubs for `launchctl`, `systemctl`, `security`, `claude` and `codex` ahead of everything on `PATH`.
#![cfg(feature = "test-seams")]
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_store::{TaskStore, assistant};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const KEY: &str = "sk-acceptance-Vq7mT2xLp9RkYw4N";

/// What the fake model answers to one request.
#[derive(Clone)]
enum Reply {
    Text(String),
    Tool(&'static str),
    Status(u16, &'static str),
    /// Read the request, then hold the connection until the client closes it.
    Hang,
}

/// A request the fake model received: its `Authorization` header and JSON body.
#[derive(Clone, Debug)]
struct Seen {
    auth: Option<String>,
    body: Value,
}

struct Model {
    port: u16,
    script: Arc<Mutex<VecDeque<Reply>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Hanging requests whose client closed the connection.
    aborted: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Drop for Model {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so its thread ends.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn completion(message: Value, finish: &str) -> String {
    json!({"id": "c", "object": "chat.completion", "created": 1, "model": "m1",
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 40, "completion_tokens": 9, "total_tokens": 49}})
    .to_string()
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&raw).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if body.len() >= len {
                return Some((head.to_owned(), body[..len].to_owned()));
            }
        }
    }
}

fn serve_one(
    mut stream: TcpStream,
    reply: Reply,
    seen: &Mutex<Vec<Seen>>,
    aborted: &AtomicUsize,
    stop: &AtomicBool,
) {
    let Some((head, body)) = read_request(&mut stream) else {
        return;
    };
    let auth = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("authorization")
            .then(|| v.trim().to_owned())
    });
    seen.lock().unwrap_or_else(|e| e.into_inner()).push(Seen {
        auth,
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
    });
    let (status, body) = match reply {
        Reply::Hang => {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
            let mut buf = [0u8; 64];
            let end = Instant::now() + Duration::from_secs(60);
            while Instant::now() < end && !stop.load(Ordering::SeqCst) {
                match stream.read(&mut buf) {
                    Ok(0) => {
                        aborted.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => {
                        aborted.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                }
            }
            return;
        }
        Reply::Status(status, body) => (status, body.to_owned()),
        Reply::Text(text) => (
            200,
            completion(json!({"role": "assistant", "content": text}), "stop"),
        ),
        Reply::Tool(name) => (
            200,
            completion(
                json!({"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call-1", "type": "function", "index": 0,
                     "function": {"name": name, "arguments": "{}"}}]}),
                "tool_calls",
            ),
        ),
    };
    let reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
}

fn model(script: Vec<Reply>) -> Model {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
    let port = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("{e}"))
        .port();
    let model = Model {
        port,
        script: Arc::new(Mutex::new(script.into())),
        seen: Arc::default(),
        aborted: Arc::default(),
        stop: Arc::default(),
    };
    let (script, seen, aborted, stop) = (
        model.script.clone(),
        model.seen.clone(),
        model.aborted.clone(),
        model.stop.clone(),
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let Ok(stream) = stream else { continue };
            let reply = script
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .unwrap_or(Reply::Text("fallback".into()));
            let (seen, aborted, stop) = (seen.clone(), aborted.clone(), stop.clone());
            std::thread::spawn(move || serve_one(stream, reply, &seen, &aborted, &stop));
        }
    });
    model
}

impl Model {
    fn push(&self, reply: Reply) {
        self.script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(reply);
    }
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn log(sb: &Sandbox, name: &str) -> std::path::PathBuf {
    sb.scratch("calls").join(format!("{name}.log"))
}

fn sandbox(model: &Model) -> Sandbox {
    let strategy = format!(
        "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\n  codex: {{kind: codex}}\n  ep: {{kind: endpoint, usage: unmetered, connection: {{api: openai-compatible, base_url: \"http://127.0.0.1:{}/v1\", key: \"env:EP_KEY\", models: [{{id: m1, context: 32000, output: 1000, tools: true}}]}}}}\nrunners:\n  codex: {{}}\nrouting:\n  - default: [codex]\n",
        model.port
    );
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy),
        ..Opts::core_off()
    });
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("EP_KEY", KEY);
    sb.set_env("PACER_TEST_ASSISTANT_LOOP_MS", "200");
    for tool in ["launchctl", "systemctl", "claude", "codex", "security"] {
        let log = log(&sb, tool);
        sb.stub_script(
            tool,
            &format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 44\n", log.display()),
        );
    }
    sb
}

fn untouched(sb: &Sandbox) {
    for tool in ["launchctl", "systemctl", "claude", "codex"] {
        let log = log(sb, tool);
        assert!(
            !log.exists(),
            "{tool} was reached: {}",
            fs::read_to_string(&log).unwrap_or_default()
        );
    }
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn result(reply: &pacer_acceptance::HttpReply) -> Value {
    let body = reply.json();
    assert_eq!(reply.status, 200, "{body}");
    body["result"].clone()
}

fn set_up(sb: &Sandbox, service: &Service) {
    let saved = sb.http(
        service,
        "assistant.settings.set",
        json!({"runner": null, "account": "ep", "expect_rev": 1}),
    );
    assert_eq!(result(&saved)["account"], "ep");
}

fn ask(sb: &Sandbox, service: &Service, text: &str, extra: Value) -> pacer_acceptance::HttpReply {
    let mut params = json!({"text": text, "scope": {"kind": "dispatch"}, "requestId": format!("r-{}", rand_id())});
    if let (Value::Object(params), Value::Object(extra)) = (&mut params, extra) {
        params.extend(extra);
    }
    sb.http(service, "assistant.ask", params)
}

fn rand_id() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// Every frame of a turn's stream until it closes (or 30 s pass).
fn frames(sb: &Sandbox, service: &Service, turn: &str) -> Vec<Value> {
    let mut stream = sb.sse(service, &format!("/v3/assistant/turns/{turn}/stream"));
    assert_eq!(stream.status, 200);
    assert_eq!(stream.content_type(), Some("text/event-stream"));
    let mut out = Vec::new();
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        let Some(data) = stream.next_data(Duration::from_secs(30)) else {
            break;
        };
        let frame: Value = serde_json::from_str(&data).unwrap_or_else(|e| panic!("{e}: {data}"));
        let done = frame.get("done").is_some();
        out.push(frame);
        if done {
            break;
        }
    }
    out
}

fn turn(sb: &Sandbox, service: &Service, id: &str) -> Value {
    result(&sb.http(service, "assistant.turn", json!({"turnId": id})))
}

fn wait_state(sb: &Sandbox, service: &Service, id: &str, state: &str) -> Value {
    let mut last = Value::Null;
    let reached = sb.wait_until(Duration::from_secs(20), || {
        last = turn(sb, service, id);
        last["state"] == state
    });
    assert!(reached, "turn {id} never reached {state}: {last}");
    last
}

/// Everything the assistant tables keep, as text.
fn stored(sb: &Sandbox) -> String {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    let db = assistant::database(&mut store).unwrap_or_else(|e| panic!("{e}"));
    let mut out = String::new();
    for table in [
        "assistant_turns",
        "assistant_items",
        "assistant_conversations",
        "assistant_usage",
    ] {
        let mut stmt = db
            .prepare(&format!("SELECT * FROM {table}"))
            .unwrap_or_else(|e| panic!("{e}"));
        let columns = stmt.column_count();
        let rows = stmt
            .query_map([], |r| {
                let mut row = Vec::new();
                for i in 0..columns {
                    let v: rusqlite::types::Value = r.get(i)?;
                    row.push(format!("{v:?}"));
                }
                Ok(row.join("|"))
            })
            .unwrap_or_else(|e| panic!("{e}"));
        for row in rows {
            out.push_str(&row.unwrap_or_else(|e| panic!("{e}")));
            out.push('\n');
        }
    }
    out
}

fn wait_thinking(sb: &Sandbox, model: &Model) {
    assert!(
        sb.wait_until(Duration::from_secs(20), || !model.seen().is_empty()),
        "the model was never called"
    );
}

#[test]
fn a_turn_streams_its_answer_runs_a_tool_records_usage_and_keeps_no_key() {
    let model = model(vec![
        Reply::Tool("budget"),
        Reply::Text(format!("All fine. The key is {KEY}, budget normal.")),
    ]);
    let sb = sandbox(&model);
    let service = sb.serve();
    set_up(&sb, &service);
    let started = result(&ask(&sb, &service, "How is my budget?", json!({})));
    let id = started["turnId"].as_str().unwrap_or_default().to_owned();
    let frames = frames(&sb, &service, &id);
    assert_eq!(frames[0], json!({"status": "connected"}));
    let text: String = frames.iter().filter_map(|f| f["delta"].as_str()).collect();
    assert!(text.starts_with("All fine."), "{frames:?}");
    assert_eq!(
        frames.last().map(|f| f["done"].clone()),
        Some(json!({"state": "done"}))
    );
    assert!(
        frames
            .iter()
            .any(|f| f["item"]["kind"] == "tool" && f["item"]["state"] == "done"),
        "{frames:?}"
    );
    let view = wait_state(&sb, &service, &id, "done");
    assert!(
        view["answer"]
            .as_str()
            .unwrap_or_default()
            .starts_with("All fine.")
    );
    assert!(view["usage"]["input"].as_u64().unwrap_or(0) > 0, "{view}");
    assert_eq!(view["usage"]["coverage"], "measured");
    // The key went to the model, and nowhere else: not to the stream, not to the store.
    let seen = model.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].auth.as_deref(),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert!(
        seen[0].body["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
    );
    assert!(
        !serde_json::to_string(&frames)
            .unwrap_or_default()
            .contains(KEY)
    );
    assert!(!stored(&sb).contains(KEY));
    let status = result(&sb.http(&service, "assistant.status", json!({})));
    assert_eq!(status["today"]["turns"], 1, "{status}");
    assert_eq!(status["available"], true, "{status}");
    drop(service);
    untouched(&sb);
}

#[test]
fn a_second_ask_conflicts_and_a_cancel_aborts_the_model_call_within_two_seconds() {
    let model = model(vec![Reply::Hang]);
    let sb = sandbox(&model);
    let service = sb.serve();
    set_up(&sb, &service);
    let first = result(&ask(&sb, &service, "Slow question", json!({})));
    let id = first["turnId"].as_str().unwrap_or_default().to_owned();
    wait_thinking(&sb, &model);
    let second = ask(&sb, &service, "Another", json!({}));
    assert_eq!(second.status, 409, "{}", second.body);
    assert_eq!(second.json()["error"]["code"], "conflict");
    // The first turn is unaffected by the refusal.
    assert_eq!(turn(&sb, &service, &id)["state"], "running");
    let at = Instant::now();
    let cancelled = result(&sb.http(&service, "assistant.cancel", json!({"turnId": id})));
    assert_eq!(cancelled, json!({"cancelled": true}));
    wait_state(&sb, &service, &id, "cancelled");
    assert!(
        sb.wait_until(Duration::from_secs(2), || model
            .aborted
            .load(Ordering::SeqCst)
            == 1),
        "the model request was not aborted"
    );
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    // The slot is free again.
    model.push(Reply::Text("Now quick.".into()));
    let next = result(&ask(&sb, &service, "Quick one", json!({})));
    wait_state(
        &sb,
        &service,
        next["turnId"].as_str().unwrap_or_default(),
        "done",
    );
    drop(service);
    untouched(&sb);
}

#[test]
fn a_rate_limit_fails_the_turn_with_a_plain_reason_over_stdio_and_still_counts() {
    let model = model(vec![Reply::Status(
        429,
        "{\"error\":{\"message\":\"slow down, provider internals here\"}}",
    )]);
    let sb = sandbox(&model);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let saved = rpc.call(
        "assistant.settings.set",
        json!({"runner": null, "account": "ep", "expect_rev": 1}),
    );
    assert!(saved.get("error").is_none(), "{saved}");
    let started = rpc.call(
        "assistant.ask",
        json!({"text": "Hi", "scope": {"kind": "dispatch"}, "requestId": "r-429"}),
    );
    let id = started["result"]["turnId"]
        .as_str()
        .unwrap_or_else(|| panic!("{started}"))
        .to_owned();
    let mut view = Value::Null;
    let ended = sb.wait_until(Duration::from_secs(20), || {
        view = rpc.call("assistant.turn", json!({"turnId": id}))["result"].clone();
        view["state"] == "error"
    });
    assert!(ended, "{view}");
    assert_eq!(view["error"], "The model call failed (rate limited).");
    let status = rpc.call("assistant.status", json!({}));
    assert_eq!(status["result"]["today"]["turns"], 1, "{status}");
    assert!(!stored(&sb).contains("provider internals"));
    drop(rpc);
    untouched(&sb);
}

#[test]
fn a_restart_mid_turn_leaves_the_turn_interrupted_and_no_stream_open() {
    let model = model(vec![Reply::Hang, Reply::Hang]);
    let sb = sandbox(&model);
    let mut service = sb.serve();
    set_up(&sb, &service);
    let first = result(&ask(&sb, &service, "Slow", json!({})));
    let id = first["turnId"].as_str().unwrap_or_default().to_owned();
    wait_thinking(&sb, &model);
    // A stop the way launchd stops it: the turn is cut short and stored as interrupted.
    assert!(
        service.terminate(Duration::from_secs(15)).is_some(),
        "serve did not stop"
    );
    let again = sb.serve();
    let view = turn(&sb, &again, &id);
    assert_eq!(view["state"], "error", "{view}");
    assert!(
        view["error"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted"),
        "{view}"
    );
    let closed = frames(&sb, &again, &id);
    assert_eq!(
        closed.last().map(|f| f["done"]["state"].clone()),
        Some(json!("error")),
        "{closed:?}"
    );
    // A crash leaves the turn running under a dead owner; the next service settles it at once.
    let mut again = again;
    let second = result(&ask(&sb, &again, "Slow again", json!({})));
    let id = second["turnId"].as_str().unwrap_or_default().to_owned();
    assert!(sb.wait_until(Duration::from_secs(20), || model.seen().len() == 2));
    assert!(again.kill_hard(Duration::from_secs(10)).is_some());
    let third = sb.serve();
    let view = wait_state(&sb, &third, &id, "error");
    assert!(
        view["error"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted"),
        "{view}"
    );
    drop(third);
    untouched(&sb);
}

#[test]
fn a_summary_runs_one_tool_less_turn_later_asks_send_it_and_a_failure_changes_nothing() {
    let model = model(vec![Reply::Status(500, "{}")]);
    let sb = sandbox(&model);
    let service = sb.serve();
    set_up(&sb, &service);
    // A chat with answered turns, on the account the settings name.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    {
        let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
        let db = assistant::database(&mut store).unwrap_or_else(|e| panic!("{e}"));
        db.execute_batch(&format!(
            "INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend) VALUES('conv-s','S',{now},{now},'ep','pacer');
             INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,scope,account) VALUES
               ('t1','conv-s',1,{now},'first question','first answer','done','{{}}','ep'),
               ('t2','conv-s',2,{now},'second question','second answer','done','{{}}','ep');"
        ))
        .unwrap_or_else(|e| panic!("{e}"));
    }
    let failed = result(&sb.http(&service, "assistant.summarise", json!({"id": "conv-s"})));
    assert_eq!(failed["summarised"], false, "{failed}");
    assert!(failed["reason"].is_string(), "{failed}");
    let conversation =
        result(&sb.http(&service, "assistant.conversation", json!({"id": "conv-s"})));
    assert_eq!(conversation["summarised"], false, "{conversation}");
    model.push(Reply::Text("SUMMARY: the user asked two questions.".into()));
    let done = result(&sb.http(&service, "assistant.summarise", json!({"id": "conv-s"})));
    assert_eq!(done, json!({"summarised": true}));
    let seen = model.seen();
    let request = &seen[1].body;
    assert!(
        request["tools"].as_array().is_none_or(Vec::is_empty),
        "{request}"
    );
    assert!(
        request.to_string().contains("<data conversation>"),
        "{request}"
    );
    // The next question carries the summary in place of the turns it stands for.
    model.push(Reply::Text("Answer after summary.".into()));
    let next = result(&ask(
        &sb,
        &service,
        "Third question",
        json!({"conversationId": "conv-s"}),
    ));
    wait_state(
        &sb,
        &service,
        next["turnId"].as_str().unwrap_or_default(),
        "done",
    );
    let sent = model.seen()[2].body.to_string();
    assert!(
        sent.contains("SUMMARY: the user asked two questions."),
        "{sent}"
    );
    assert!(!sent.contains("first answer"), "{sent}");
    // Each summary attempt counts against the day, as the question does.
    let status = result(&sb.http(&service, "assistant.status", json!({})));
    assert_eq!(status["today"]["turns"], 3, "{status}");
    drop(service);
    untouched(&sb);
}
