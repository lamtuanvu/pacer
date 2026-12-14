//! The protocol-speaking ACP stub: a fake `opencode acp` and `grok agent
//! stdio` (one binary, run under either name), so no test ever runs the real
//! agents or reads their real configuration.
//!
//! The `pacer-stub-acp` binary plays a [`Scenario`] read from
//! `PACER_STUB_ACP_SCENARIO` and appends what it saw to `PACER_STUB_LOG`: argv,
//! cwd, the directories it was given, the names of any `PACER_*` variables
//! (a token or grant would show), every stdin message and every permission
//! decision, one JSON object per line.
//!
//! Protocol: ACP over JSON-RPC 2.0, newline-delimited. The frames follow the
//! TypeScript assistant's recordings of opencode 2.2.3
//! (`test/fixtures/opencode-acp.mjs`); the rest is the public spec.
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

pub const SCENARIO_ENV: &str = "PACER_STUB_ACP_SCENARIO";
pub const LOG_ENV: &str = "PACER_STUB_LOG";
/// How long the stub waits for an answer before it gives up (exit 3).
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// The options a stock permission request offers.
pub fn standard_options() -> Value {
    json!([
        {"optionId": "once", "kind": "allow_once", "name": "Allow once"},
        {"optionId": "always", "kind": "allow_always", "name": "Always allow"},
        {"optionId": "reject", "kind": "reject_once", "name": "Reject"},
    ])
}

/// One thing the stub does inside a `session/prompt`.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// An `agent_message_chunk`.
    Text(String),
    /// A tool call and its `session/request_permission`; waits for the
    /// answer. `kind` `None` omits the field.
    Permission {
        kind: Option<String>,
        title: String,
        options: Value,
    },
    /// An agent request of an unknown method (drift); waits for the answer.
    Request(String),
    /// A `usage_update`.
    Usage {
        used: u64,
        size: u64,
        cost: Option<f64>,
    },
    Sleep(u64),
    /// Blocks until `session/cancel`; then, if `permission_on_cancel`, asks
    /// one permission (the race a real agent can lose) and waits for the
    /// answer; the prompt ends `cancelled`.
    WaitCancel {
        permission_on_cancel: bool,
    },
    WriteFile {
        path: String,
        text: String,
    },
    /// End the prompt with this `stopReason` and the standard usage.
    End(String),
    /// End the prompt with a JSON-RPC error.
    Fail(String),
}

impl Act {
    pub fn text(text: &str) -> Self {
        Self::Text(text.into())
    }
    pub fn tool(kind: &str, title: &str) -> Self {
        Self::Permission {
            kind: Some(kind.into()),
            title: title.into(),
            options: standard_options(),
        }
    }
    pub fn end() -> Self {
        Self::End("end_turn".into())
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Text(t) => json!({"text": t}),
            Self::Permission {
                kind,
                title,
                options,
            } => json!({"permission": {"kind": kind, "title": title, "options": options}}),
            Self::Request(m) => json!({"request": m}),
            Self::Usage { used, size, cost } => {
                json!({"usage": {"used": used, "size": size, "cost": cost}})
            }
            Self::Sleep(ms) => json!({"sleep_ms": ms}),
            Self::WaitCancel {
                permission_on_cancel,
            } => json!({"wait_cancel": {"permission_on_cancel": permission_on_cancel}}),
            Self::WriteFile { path, text } => json!({"write_file": {"path": path, "text": text}}),
            Self::End(reason) => json!({"end": reason}),
            Self::Fail(m) => json!({"fail": m}),
        }
    }
}

/// What the stub does for a whole run.
#[derive(Debug, Clone, PartialEq)]
pub struct Scenario {
    /// `protocolVersion` in the `initialize` response.
    pub protocol_version: u64,
    /// `agentCapabilities.loadSession`.
    pub load_session: bool,
    /// `session/load` for a known id fails (an unknown id always does).
    pub refuse_load: bool,
    pub refuse_initialize: bool,
    pub session_id: String,
    pub agent_name: String,
    pub agent_version: String,
    /// Sent as replayed `agent_message_chunk`s while `session/load` runs
    /// (opencode replays history as updates but does not rehydrate).
    pub replay: Vec<String>,
    /// What `session/set_config_option` reports as the model; `None` echoes
    /// the requested value.
    pub model_reported: Option<String>,
    /// One list per `session/prompt`, in order. A prompt past the list ends
    /// with a short text and `end_turn`.
    pub turns: Vec<Vec<Act>>,
    /// Exit after the last scripted prompt instead of waiting for stdin to
    /// close.
    pub exit_after_turns: bool,
    pub exit_code: i32,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            protocol_version: 1,
            load_session: true,
            refuse_load: false,
            refuse_initialize: false,
            session_id: "ses_stub_1".into(),
            agent_name: "OpenCode".into(),
            agent_version: "2.2.3-stub".into(),
            replay: vec![],
            model_reported: None,
            turns: vec![],
            exit_after_turns: false,
            exit_code: 0,
        }
    }
}

impl Scenario {
    /// One prompt that writes `out.txt` and completes with `text`.
    pub fn ok(text: &str) -> Self {
        Self {
            turns: vec![vec![
                Act::WriteFile {
                    path: "out.txt".into(),
                    text: "done\n".into(),
                },
                Act::text(text),
                Act::end(),
            ]],
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "protocol_version": self.protocol_version,
            "load_session": self.load_session,
            "refuse_load": self.refuse_load,
            "refuse_initialize": self.refuse_initialize,
            "session_id": self.session_id,
            "agent_name": self.agent_name,
            "agent_version": self.agent_version,
            "replay": self.replay,
            "model_reported": self.model_reported,
            "turns": self.turns.iter()
                .map(|t| Value::Array(t.iter().map(Act::to_json).collect()))
                .collect::<Vec<_>>(),
            "exit_after_turns": self.exit_after_turns,
            "exit": self.exit_code,
        })
    }
}

enum Input {
    Line(Value),
    Eof,
}

/// Why a prompt stopped early.
enum Stop {
    Eof,
    Timeout,
}

struct Stub {
    mcp: Value,
    scenario: Value,
    log: Option<std::fs::File>,
    out: std::io::Stdout,
    rx: Receiver<Input>,
    session: String,
    cwd: String,
    requests: u64,
    cancelled: bool,
    eof: bool,
}

impl Stub {
    fn log(&mut self, entry: Value) {
        if let Some(f) = &mut self.log {
            let line = format!("{entry}\n");
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }

    fn emit(&mut self, msg: Value) {
        let mut out = self.out.lock();
        let _ = writeln!(out, "{msg}");
        let _ = out.flush();
    }

    fn respond(&mut self, id: &Value, result: Value) {
        self.emit(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn fail(&mut self, id: &Value, code: i64, message: &str) {
        self.emit(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
    }

    fn update(&mut self, update: Value) {
        let session = self.session.clone();
        self.emit(json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": session, "update": update}}));
    }

    fn next(&mut self, timeout: Duration) -> Result<Value, Stop> {
        if self.eof {
            return Err(Stop::Eof);
        }
        match self.rx.recv_timeout(timeout) {
            Ok(Input::Line(msg)) => {
                self.log(json!({"stdin": msg}));
                if msg["method"] == "session/cancel" {
                    self.cancelled = true;
                }
                Ok(msg)
            }
            Ok(Input::Eof) | Err(RecvTimeoutError::Disconnected) => {
                self.eof = true;
                Err(Stop::Eof)
            }
            Err(RecvTimeoutError::Timeout) => Err(Stop::Timeout),
        }
    }

    /// A request pacer sends outside a prompt, or one the stub does not
    /// serve.
    fn serve(&mut self, msg: &Value) {
        let id = msg["id"].clone();
        let params = &msg["params"];
        match msg["method"].as_str().unwrap_or("") {
            "initialize" => {
                if self.scenario["refuse_initialize"] == true {
                    self.fail(&id, -32000, "initialize refused by the stub");
                    return;
                }
                let s = &self.scenario;
                let result = json!({
                    "protocolVersion": s["protocol_version"],
                    "agentCapabilities": {"loadSession": s["load_session"],
                        "mcpCapabilities": {"http": true, "sse": false}},
                    "agentInfo": {"name": s["agent_name"], "version": s["agent_version"]},
                });
                self.respond(&id, result);
            }
            "session/new" => {
                if self.scenario["ask"] == true {
                    self.mcp = super::ask::acp_mcp(&params["mcpServers"], &self.scenario);
                    if params["mcpServers"] != json!([]) && !super::ask::valid_mcp(&self.mcp) {
                        self.fail(&id, -32602, "invalid injected MCP config");
                        return;
                    }
                }

                let ok = params["cwd"]
                    .as_str()
                    .is_some_and(|c| canonical(c) == self.cwd)
                    && (params["mcpServers"] == json!([])
                        || (self.scenario["ask"] == true && params["mcpServers"].is_array()));
                self.log(json!({"session_new": params, "ok": ok}));
                if !ok {
                    self.fail(&id, -32602, "cwd or mcpServers is not what pacer promises");
                    return;
                }
                self.session = self.scenario["session_id"]
                    .as_str()
                    .unwrap_or("ses_stub_1")
                    .to_string();
                let session = self.session.clone();
                self.respond(
                    &id,
                    json!({"sessionId": session, "configOptions": [], "_meta": {"mcpTools": if super::ask::valid_mcp(&self.mcp) && self.scenario["ask_unhealthy"] != true {super::ask::tool_names().iter().map(|t|format!("pacer_{t}")).collect::<Vec<_>>()} else {vec![]}}}),
                );
            }
            "session/load" => {
                if self.scenario["ask"] == true {
                    self.mcp = super::ask::acp_mcp(&params["mcpServers"], &self.scenario);
                    if params["mcpServers"] != json!([]) && !super::ask::valid_mcp(&self.mcp) {
                        self.fail(&id, -32602, "invalid injected MCP config");
                        return;
                    }
                }

                let wanted = params["sessionId"].as_str().unwrap_or("").to_string();
                let ok = params["cwd"]
                    .as_str()
                    .is_some_and(|c| canonical(c) == self.cwd)
                    && (params["mcpServers"] == json!([])
                        || (self.scenario["ask"] == true && params["mcpServers"].is_array()));
                self.log(json!({"session_load": params, "ok": ok}));
                if !ok || wanted == "ses_gone" || self.scenario["refuse_load"] == true {
                    self.fail(&id, -32000, "Session not found");
                    return;
                }
                self.session = wanted;
                let replay = self.scenario["replay"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for text in replay {
                    self.update(json!({"sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": text}}));
                }
                self.respond(&id, json!({"modes": null,"_meta":{"mcpTools":if super::ask::valid_mcp(&self.mcp) {super::ask::tool_names().iter().map(|t|format!("pacer_{t}")).collect::<Vec<_>>()} else {vec![]}}}));
            }
            "session/set_config_option" => {
                let value = params["value"].clone();
                self.log(json!({"set_config_option": params}));
                let current = match self.scenario["model_reported"].as_str() {
                    Some(m) => json!(m),
                    None => value,
                };
                self.respond(
                    &id,
                    json!({"configOptions": [{"id": params["configId"], "currentValue": current}]}),
                );
            }
            other => {
                if !id.is_null() {
                    self.fail(&id, -32601, &format!("Method not found: {other}"));
                }
            }
        }
    }

    /// Waits for the response to `request_id`, noting a cancel meanwhile.
    fn await_answer(&mut self, request_id: &str) -> Result<Value, Stop> {
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Stop::Timeout);
            }
            let msg = self.next(left)?;
            if msg.get("method").is_none() && msg["id"].as_str() == Some(request_id) {
                return Ok(msg);
            }
        }
    }

    fn permission(&mut self, kind: Option<&str>, title: &str, options: &Value) -> Result<(), Stop> {
        self.requests += 1;
        let id = format!("perm-{}", self.requests);
        let tool = format!("tool-{}", self.requests);
        let mut call = json!({"toolCallId": tool, "title": title, "status": "pending"});
        if let Some(k) = kind {
            call["kind"] = k.into();
        }
        self.update(
            json!({"sessionUpdate": "tool_call", "toolCallId": tool, "title": title,
            "kind": kind, "status": "pending"}),
        );
        let session = self.session.clone();
        self.emit(
            json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": {"sessionId": session, "toolCall": call, "options": options}}),
        );
        let answer = self.await_answer(&id)?;
        self.log(json!({"decision": {"kind": kind, "title": title, "answer": answer}}));
        let selected = answer["result"]["outcome"]["outcome"] == "selected";
        let chosen = answer["result"]["outcome"]["optionId"].clone();
        let allowed = selected
            && options.as_array().is_some_and(|o| {
                o.iter()
                    .any(|o| o["optionId"] == chosen && o["kind"] == "allow_once")
            });
        if allowed && self.scenario["ask"] == true {
            let result = super::ask::call_mcp(&self.mcp);
            self.log(json!({"mcp_result":result}));
        }
        self.update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": tool,
            "title": title, "status": if allowed { "completed" } else { "failed" }}),
        );
        Ok(())
    }

    fn end(&mut self, id: &Value, reason: &str) {
        self.respond(
            id,
            json!({"stopReason": reason,
                "usage": {"inputTokens": 120, "outputTokens": 40, "totalTokens": 160}}),
        );
    }

    /// Plays one prompt. `Ok(true)` when it ended the prompt already.
    fn act(&mut self, act: &Value, id: &Value) -> Result<bool, Stop> {
        if let Some(frame) = act.get("emit") {
            self.emit(frame.clone());
        } else if let Some(t) = act.get("text").and_then(Value::as_str) {
            self.update(json!({"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": t}}));
        } else if let Some(p) = act.get("permission") {
            let kind = p["kind"].as_str();
            self.permission(kind, p["title"].as_str().unwrap_or("tool"), &p["options"])?;
        } else if let Some(method) = act.get("request").and_then(Value::as_str) {
            self.requests += 1;
            let rid = format!("req-{}", self.requests);
            self.emit(json!({"jsonrpc": "2.0", "id": rid, "method": method, "params": {}}));
            let answer = self.await_answer(&rid)?;
            self.log(json!({"decision": {"request": method, "answer": answer}}));
        } else if let Some(u) = act.get("usage") {
            let mut update =
                json!({"sessionUpdate": "usage_update", "used": u["used"], "size": u["size"]});
            if let Some(cost) = u["cost"].as_f64() {
                update["cost"] = json!({"amount": cost, "currency": "USD"});
            }
            self.update(update);
        } else if let Some(ms) = act.get("sleep_ms").and_then(Value::as_u64) {
            let end = Instant::now() + Duration::from_millis(ms);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                match self.next(left) {
                    Ok(_) | Err(Stop::Timeout) => {}
                    Err(Stop::Eof) => std::thread::sleep(left),
                }
            }
        } else if let Some(w) = act.get("wait_cancel") {
            let deadline = Instant::now() + ANSWER_WITHIN;
            while !self.cancelled {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Stop::Timeout);
                }
                self.next(left)?;
            }
            if w["permission_on_cancel"] == true {
                self.permission(Some("edit"), "late edit", &standard_options())?;
            }
            self.end(id, "cancelled");
            return Ok(true);
        } else if let Some(file) = act.get("write_file") {
            let path = file["path"].as_str().unwrap_or("out.txt");
            let _ = std::fs::write(path, file["text"].as_str().unwrap_or(""));
        } else if let Some(reason) = act.get("end").and_then(Value::as_str) {
            self.end(id, reason);
            return Ok(true);
        } else if let Some(message) = act.get("fail").and_then(Value::as_str) {
            self.fail(id, -32000, message);
            return Ok(true);
        }
        Ok(false)
    }

    fn prompt(&mut self, index: usize, msg: &Value) -> Result<(), Stop> {
        let text: String = msg["params"]["prompt"]
            .as_array()
            .map(|p| p.iter().filter_map(|b| b["text"].as_str()).collect())
            .unwrap_or_default();
        let session = msg["params"]["sessionId"].clone();
        self.log(json!({"prompt": text, "session": session, "turn": index}));
        self.cancelled = false;
        let id = msg["id"].clone();
        let acts = self.scenario["turns"]
            .get(index)
            .and_then(Value::as_array)
            .cloned();
        match acts {
            Some(acts) => {
                for act in &acts {
                    if self.act(act, &id)? {
                        return Ok(());
                    }
                }
                self.end(&id, "end_turn");
            }
            None => {
                self.update(json!({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ok"}}));
                self.end(&id, "end_turn");
            }
        }
        Ok(())
    }

    fn run(&mut self) -> i32 {
        let code = self.scenario["exit"].as_i64().unwrap_or(0) as i32;
        let scripted = self.scenario["turns"].as_array().map_or(0, Vec::len);
        let mut prompts = 0usize;
        loop {
            let msg = match self.next(Duration::from_secs(3600)) {
                Ok(msg) => msg,
                Err(Stop::Timeout) => continue,
                Err(Stop::Eof) => return code,
            };
            if msg["method"] == "session/prompt" {
                match self.prompt(prompts, &msg) {
                    Ok(()) => {}
                    Err(Stop::Eof) => return code,
                    Err(Stop::Timeout) => return 3,
                }
                prompts += 1;
                if self.scenario["exit_after_turns"] == true && prompts >= scripted {
                    return code;
                }
            } else if msg.get("method").is_some() && !msg["id"].is_null() {
                self.serve(&msg);
            }
        }
    }
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).cloned()
}

fn canonical(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

/// The stub's entry point; returns the exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let name = std::path::Path::new(&args[0])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let scenario: Value = std::env::var(SCENARIO_ENV)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| Scenario::default().to_json());
    let name = if scenario["ask"] == true {
        "opencode".to_string()
    } else {
        name
    };
    if super::ask::version(&scenario, "2.2.3") {
        return 0;
    }
    let log = std::env::var(LOG_ENV).ok().and_then(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });
    let cwd = std::env::current_dir()
        .map(|p| canonical(&p.display().to_string()))
        .unwrap_or_default();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let msg = serde_json::from_str(&line).unwrap_or_else(|_| json!({"_raw": line}));
            if tx.send(Input::Line(msg)).is_err() {
                return;
            }
        }
        let _ = tx.send(Input::Eof);
    });
    let mut stub = Stub {
        mcp: Value::Null,
        scenario,
        log,
        out: std::io::stdout(),
        rx,
        session: String::new(),
        cwd: cwd.clone(),
        requests: 0,
        cancelled: false,
        eof: false,
    };
    let env = |k: &str| std::env::var(k).ok();
    let mut pacer_vars: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k.starts_with("PACER_"))
        .collect();
    pacer_vars.sort();
    if stub.scenario["ask"] == true {
        stub.log(json!({"ask_snapshot":super::ask::snapshot()}));
    }
    stub.log(json!({
        "name": name, "argv": args, "cwd": cwd, "home": env("HOME"),
        "xdg_config_home": env("XDG_CONFIG_HOME"), "xdg_data_home": env("XDG_DATA_HOME"),
        "pacer_home": env("PACER_HOME"), "pacer_vars": pacer_vars,
        "opencode_config": env("OPENCODE_CONFIG_CONTENT"),
    }));
    // The argv table the driver promises.
    let rest = &args[1..];
    let launched = match name.as_str() {
        "opencode" => {
            rest.first().map(String::as_str) == Some("acp")
                && (stub.scenario["ask"] == true
                    || flag(rest, "--cwd").is_some_and(|c| canonical(&c) == cwd))
        }
        "grok" => {
            rest.ends_with(&["agent".to_string(), "stdio".to_string()])
                && flag(rest, "--cwd").is_some_and(|c| canonical(&c) == cwd)
        }
        _ => false,
    };
    if !launched {
        eprintln!("acp stub: unexpected invocation {args:?}");
        stub.log(json!({"refused": args}));
        return 1;
    }
    let code = stub.run();
    stub.log(json!({"exit": code}));
    code
}
