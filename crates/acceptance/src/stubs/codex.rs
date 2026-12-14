//! The protocol-speaking `codex` stub: a fake `codex app-server` that speaks
//! the JSON-RPC the Codex driver uses (`pacer-agents`), so no test ever runs
//! the real CLI or reads a real `~/.codex`.
//!
//! The `pacer-stub-codex` binary plays a [`Scenario`] read from
//! `PACER_STUB_CODEX_SCENARIO` and appends what it saw to `PACER_STUB_LOG`
//! (argv, the directories it was given, the `PACER_*` names in its
//! environment, every stdin message and every answer to its requests), one
//! JSON object per line.
//!
//! Protocol, as `codex-turn.ts` and the app-server docs describe it: answers
//! `initialize`, waits for `initialized`, answers `thread/start` or
//! `thread/resume` with the scenario's settings, plays one script per
//! `turn/start` and ends it with `turn/completed`; answers `turn/interrupt`;
//! exits at stdin end-of-file.
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

pub const SCENARIO_ENV: &str = "PACER_STUB_CODEX_SCENARIO";
pub const LOG_ENV: &str = "PACER_STUB_LOG";
/// How long the stub waits for an answer before it gives up (exit 3).
const ANSWER_WITHIN: Duration = Duration::from_secs(60);
pub const THREAD: &str = "019a0000-0000-7000-8000-00000000c0de";

/// One thing the stub does inside a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// Write the value as one line.
    Emit(Value),
    /// An `agentMessage` item: started, two deltas, completed with the text.
    Text(String),
    /// A server request with this method (an approval, a question or drift)
    /// and these params; waits for pacer's answer and logs it as a decision.
    Request {
        method: String,
        params: Value,
    },
    /// A `commandExecution` item, started and completed.
    Command(String),
    /// `thread/tokenUsage/updated` with these totals.
    Usage(Value),
    /// An `error` notification.
    Error {
        message: String,
        info: Value,
        will_retry: bool,
    },
    Sleep(u64),
    /// Blocks until `turn/interrupt` arrives; the turn then ends interrupted.
    WaitInterrupt,
    WriteFile {
        path: String,
        text: String,
    },
    /// `turn/completed` with this status and error; without it the turn
    /// completes with the scenario's token usage.
    Complete {
        status: String,
        error: Value,
    },
}

impl Act {
    pub fn text(text: &str) -> Self {
        Self::Text(text.into())
    }
    pub fn request(method: &str, params: Value) -> Self {
        Self::Request {
            method: method.into(),
            params,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Emit(v) => json!({"emit": v}),
            Self::Text(t) => json!({"text": t}),
            Self::Request { method, params } => json!({"request": method, "params": params}),
            Self::Command(c) => json!({"command": c}),
            Self::Usage(u) => json!({"usage": u}),
            Self::Error {
                message,
                info,
                will_retry,
            } => json!({"error": {"message": message, "info": info, "will_retry": will_retry}}),
            Self::Sleep(ms) => json!({"sleep_ms": ms}),
            Self::WaitInterrupt => json!({"wait_interrupt": true}),
            Self::WriteFile { path, text } => json!({"write_file": {"path": path, "text": text}}),
            Self::Complete { status, error } => {
                json!({"complete": {"status": status, "error": error}})
            }
        }
    }
}

/// What the stub does for a whole run.
#[derive(Debug, Clone, PartialEq)]
pub struct Scenario {
    /// The version in the `initialize` response's `userAgent`.
    pub version: String,
    /// Answer an `initialize` that asks for `experimentalApi` with an error.
    pub refuse_experimental: bool,
    /// The `approvalPolicy` and `sandbox` the thread response reports
    /// (`None` omits the field).
    pub approval_policy: Option<Value>,
    pub sandbox: Option<Value>,
    pub model: String,
    /// One list per `turn/start`, in order. A turn past the list answers "ok".
    pub turns: Vec<Vec<Act>>,
    /// Where the default completion reports tokens: `turn` (0.173.0
    /// `turn.tokenUsage`), `thread` (`thread/tokenUsage/updated`) or `none`.
    pub token_usage: String,
    /// Exit after the last scripted turn instead of waiting for end-of-file.
    pub exit_after_turns: bool,
    pub exit_code: i32,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            version: "0.173.0".into(),
            refuse_experimental: false,
            approval_policy: Some(json!("never")),
            sandbox: Some(json!({"type": "dangerFullAccess"})),
            model: "gpt-6.2-sol".into(),
            turns: vec![],
            token_usage: "turn".into(),
            exit_after_turns: false,
            exit_code: 0,
        }
    }
}

impl Scenario {
    /// One turn that writes `out.txt` and completes with `text`.
    pub fn ok(text: &str) -> Self {
        Self {
            turns: vec![vec![
                Act::WriteFile {
                    path: "out.txt".into(),
                    text: "done\n".into(),
                },
                Act::text(text),
            ]],
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        let acts = |list: &[Act]| Value::Array(list.iter().map(Act::to_json).collect());
        json!({
            "version": self.version,
            "refuse_experimental": self.refuse_experimental,
            "approval_policy": self.approval_policy,
            "sandbox": self.sandbox,
            "model": self.model,
            "turns": self.turns.iter().map(|t| acts(t)).collect::<Vec<_>>(),
            "token_usage": self.token_usage,
            "exit_after_turns": self.exit_after_turns,
            "exit": self.exit_code,
        })
    }
}

enum Input {
    Line(Value),
    Eof,
}

/// Why a turn stopped early.
enum Stop {
    Interrupted,
    Eof,
    Timeout,
}

struct Stub {
    mcp: Value,
    scenario: Value,
    log: Option<std::fs::File>,
    out: std::io::Stdout,
    rx: Receiver<Input>,
    thread: Option<String>,
    turn: String,
    turns: u64,
    requests: u64,
    items: u64,
    initialized: bool,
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

    fn notify(&mut self, method: &str, params: Value) {
        self.emit(json!({"method": method, "params": params}));
    }

    fn next(&mut self, timeout: Duration) -> Result<Value, Stop> {
        if self.eof {
            return Err(Stop::Eof);
        }
        match self.rx.recv_timeout(timeout) {
            Ok(Input::Line(msg)) => {
                self.log(json!({"stdin": msg}));
                Ok(msg)
            }
            Ok(Input::Eof) | Err(RecvTimeoutError::Disconnected) => {
                self.eof = true;
                Err(Stop::Eof)
            }
            Err(RecvTimeoutError::Timeout) => Err(Stop::Timeout),
        }
    }

    /// The thread response with the scenario's settings.
    fn thread_result(&self, thread: &str) -> Value {
        let mut result = json!({"thread": {"id": thread}, "model": self.scenario["model"],
            "cwd": std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default()});
        for (key, field) in [
            ("approvalPolicy", "approval_policy"),
            ("sandbox", "sandbox"),
        ] {
            if let Some(v) = self.scenario.get(field).filter(|v| !v.is_null()) {
                result[key] = v.clone();
            }
        }
        result
    }

    /// Serves a request from pacer that may arrive at any time. Returns true
    /// for an interrupt; `turn/start` is left to the caller.
    fn serve(&mut self, msg: &Value) -> bool {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let ok = |result: Value| json!({"id": id, "result": result});
        let fail = |code: i64, message: &str| json!({"id": id, "error": {"code": code, "message": message}});
        match msg["method"].as_str().unwrap_or("") {
            "initialize" => {
                let wants = params["capabilities"]["experimentalApi"] == true;
                let reply = if wants && self.scenario["refuse_experimental"] == true {
                    fail(
                        -32600,
                        "experimentalApi is not supported by this app-server",
                    )
                } else {
                    let agent = format!(
                        "codex_cli_rs/{} (stub) pacer",
                        self.scenario["version"].as_str().unwrap_or("0.0.0")
                    );
                    ok(json!({"userAgent": agent}))
                };
                self.emit(reply);
                false
            }
            "config/read" if self.scenario["ask"] == true => {
                self.emit(ok(self.scenario.get("ask_config").cloned().unwrap_or(
                    json!({"config":{"mcp_servers":{"other":{}}},"origins":{}}),
                )));
                false
            }
            "mcpServerStatus/list" if self.scenario["ask"] == true => {
                self.emit(ok(json!({"data":[{"name":"pacer","runtimeStatus":if self.scenario["ask_unhealthy"] == true || !super::ask::valid_mcp(&self.mcp) {"failed"} else {"connected"},"tools":{"tasks_list":{}}}]})));
                false
            }
            "model/list" if self.scenario["ask"] == true => {
                self.emit(ok(
                    json!({"data":self.scenario.get("ask_models").cloned().unwrap_or(json!([]))}),
                ));
                false
            }
            "initialized" => {
                self.initialized = true;
                false
            }
            "thread/start" => {
                if self.scenario["ask"] == true {
                    self.mcp = super::ask::codex_mcp(&params["config"], &self.scenario);
                    let enabled = params["config"]["mcp_servers.pacer.enabled"] == true;
                    if enabled && !super::ask::valid_mcp(&self.mcp) {
                        self.emit(fail(-32602, "invalid injected MCP config"));
                        return false;
                    }
                }

                let reply = if self.initialized {
                    self.thread = Some(THREAD.into());
                    ok(self.thread_result(THREAD))
                } else {
                    fail(-32600, "not initialized")
                };
                self.emit(reply);
                false
            }
            "thread/resume" => {
                if self.scenario["ask"] == true {
                    self.mcp = super::ask::codex_mcp(&params["config"], &self.scenario);
                    let enabled = params["config"]["mcp_servers.pacer.enabled"] == true;
                    if enabled && !super::ask::valid_mcp(&self.mcp) {
                        self.emit(fail(-32602, "invalid injected MCP config"));
                        return false;
                    }
                }

                let thread = params["threadId"].as_str().unwrap_or("").to_string();
                let reply = if !self.initialized {
                    fail(-32600, "not initialized")
                } else if thread.starts_with("th_gone") || thread.is_empty() {
                    fail(-32600, &format!("no rollout found for thread id {thread}"))
                } else {
                    self.thread = Some(thread.clone());
                    ok(self.thread_result(&thread))
                };
                self.emit(reply);
                false
            }
            "turn/interrupt" => {
                self.emit(ok(json!({})));
                params["turnId"].as_str() == Some(self.turn.as_str())
            }
            "" => false,
            other => {
                let reply = fail(-32601, &format!("unknown method {other}"));
                self.emit(reply);
                false
            }
        }
    }

    fn await_answer(&mut self, id: &str) -> Result<Value, Stop> {
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Stop::Timeout);
            }
            let msg = self.next(left)?;
            if msg.get("method").is_none() && msg["id"].as_str() == Some(id) {
                return Ok(msg);
            }
            if msg.get("method").is_some() && self.serve(&msg) {
                return Err(Stop::Interrupted);
            }
        }
    }

    fn ids(&self) -> Value {
        json!({"threadId": self.thread, "turnId": self.turn})
    }

    fn act(&mut self, act: &Value) -> Result<(), Stop> {
        let ids = self.ids();
        let with = |extra: Value| {
            let mut p = ids.clone();
            if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                p.extend(e.clone());
            }
            p
        };
        if let Some(v) = act.get("emit") {
            self.emit(v.clone());
        } else if let Some(t) = act.get("text").and_then(Value::as_str) {
            self.items += 1;
            let item = format!("msg_{}", self.items);
            self.notify(
                "item/started",
                with(json!({"item": {"id": item, "type": "agentMessage", "text": ""}})),
            );
            let mid = t
                .char_indices()
                .nth(t.chars().count() / 2)
                .map_or(0, |(i, _)| i);
            for chunk in [&t[..mid], &t[mid..]] {
                if !chunk.is_empty() {
                    self.notify(
                        "item/agentMessage/delta",
                        with(json!({"itemId": item, "delta": chunk})),
                    );
                }
            }
            self.notify(
                "item/completed",
                with(json!({"item": {"id": item, "type": "agentMessage", "text": t}})),
            );
        } else if let Some(method) = act.get("request").and_then(Value::as_str) {
            self.requests += 1;
            let id = format!("srv-{}", self.requests);
            let params = with(act.get("params").cloned().unwrap_or(json!({})));
            self.emit(json!({"id": id, "method": method, "params": params}));
            let answer = self.await_answer(&id)?;
            self.log(json!({"decision": {"method": method, "answer": answer}}));
            if self.scenario["ask"] == true && answer["result"]["action"] == "accept" {
                let result = super::ask::call_mcp(&self.mcp);
                self.log(json!({"mcp_result":result}));
            }
        } else if let Some(cmd) = act.get("command").and_then(Value::as_str) {
            self.items += 1;
            let item = format!("cmd_{}", self.items);
            for (method, status) in [
                ("item/started", "inProgress"),
                ("item/completed", "completed"),
            ] {
                self.notify(
                    method,
                    with(json!({"item": {"id": item, "type": "commandExecution",
                        "command": cmd, "status": status}})),
                );
            }
        } else if let Some(total) = act.get("usage") {
            self.notify(
                "thread/tokenUsage/updated",
                with(json!({"tokenUsage": {"total": total, "last": total}})),
            );
        } else if let Some(e) = act.get("error") {
            self.notify(
                "error",
                with(json!({"willRetry": e["will_retry"],
                    "error": {"message": e["message"], "codexErrorInfo": e["info"]}})),
            );
        } else if let Some(ms) = act.get("sleep_ms").and_then(Value::as_u64) {
            let end = Instant::now() + Duration::from_millis(ms);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                match self.next(left) {
                    Ok(msg) if msg.get("method").is_some() => {
                        if self.serve(&msg) {
                            return Err(Stop::Interrupted);
                        }
                    }
                    Ok(_) | Err(Stop::Timeout) => {}
                    Err(stop) => return Err(stop),
                }
            }
        } else if act.get("wait_interrupt").is_some() {
            loop {
                let msg = self.next(ANSWER_WITHIN)?;
                if msg.get("method").is_some() && self.serve(&msg) {
                    return Err(Stop::Interrupted);
                }
            }
        } else if let Some(file) = act.get("write_file") {
            let path = file["path"].as_str().unwrap_or("out.txt");
            let _ = std::fs::write(path, file["text"].as_str().unwrap_or(""));
        } else if let Some(c) = act.get("complete") {
            self.complete(
                c["status"].as_str().unwrap_or("completed"),
                c["error"].clone(),
            );
        }
        Ok(())
    }

    fn complete(&mut self, status: &str, error: Value) {
        let mut turn = json!({"id": self.turn, "status": status, "items": []});
        if !error.is_null() {
            turn["error"] = error;
        }
        if status == "completed" {
            match self.scenario["token_usage"].as_str() {
                Some("turn") => turn["tokenUsage"] = json!({"inputTokens": 110, "outputTokens": 6}),
                Some("thread") => {
                    let n = self.turns;
                    let total = json!({"inputTokens": 1000 * n, "cachedInputTokens": 400 * n,
                        "outputTokens": 300 * n, "reasoningOutputTokens": 120 * n,
                        "totalTokens": 1300 * n});
                    let params = self.ids();
                    let mut params = params;
                    params["tokenUsage"] = json!({"total": total, "last": total});
                    self.notify("thread/tokenUsage/updated", params);
                }
                _ => {}
            }
        }
        let thread = self.thread.clone();
        self.notify("turn/completed", json!({"threadId": thread, "turn": turn}));
    }

    fn turn(&mut self, start: &Value) {
        self.turns += 1;
        self.turn = format!("turn_{}", self.turns);
        let id = start.get("id").cloned().unwrap_or(Value::Null);
        let turn = self.turn.clone();
        self.emit(json!({"id": id, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}}));
        let thread = self.thread.clone();
        self.notify(
            "turn/started",
            json!({"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}),
        );
        let index = (self.turns - 1) as usize;
        let acts = self.scenario["turns"]
            .get(index)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| vec![json!({"text": "ok"})]);
        let completes = acts.iter().any(|a| a.get("complete").is_some());
        let mut outcome = Ok(());
        for act in &acts {
            outcome = self.act(act);
            if outcome.is_err() {
                break;
            }
        }
        match outcome {
            Ok(()) if !completes => self.complete("completed", Value::Null),
            Ok(()) => {}
            Err(Stop::Interrupted) => self.complete("interrupted", Value::Null),
            Err(Stop::Eof) | Err(Stop::Timeout) => {}
        }
    }

    fn run(&mut self) -> i32 {
        let code = self.scenario["exit"].as_i64().unwrap_or(0) as i32;
        let scripted = self.scenario["turns"].as_array().map_or(0, Vec::len) as u64;
        loop {
            let msg = match self.next(Duration::from_secs(3600)) {
                Ok(msg) => msg,
                Err(Stop::Timeout) => continue,
                Err(_) => break,
            };
            if msg["method"] == "turn/start" {
                if self.thread.is_none() {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    self.emit(json!({"id": id, "error": {"code": -32600, "message": "no thread"}}));
                    continue;
                }
                self.turn(&msg);
                if self.eof {
                    break;
                }
                if self.scenario["exit_after_turns"] == true && self.turns >= scripted {
                    return code;
                }
            } else {
                self.serve(&msg);
            }
        }
        code
    }
}

/// The stub's entry point; returns the exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let scenario: Value = std::env::var(SCENARIO_ENV)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| Scenario::default().to_json());
    if super::ask::version(&scenario, "0.173.0") {
        return 0;
    }
    let log = std::env::var(LOG_ENV).ok().and_then(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });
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
        thread: None,
        turn: String::new(),
        turns: 0,
        requests: 0,
        items: 0,
        initialized: false,
        eof: false,
    };
    let env = |k: &str| std::env::var(k).ok();
    let mut pacer: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k.starts_with("PACER_"))
        .collect();
    pacer.sort();
    if stub.scenario["ask"] == true {
        stub.log(json!({"ask_snapshot":super::ask::snapshot()}));
    }
    stub.log(json!({
        "argv": args, "cwd": std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        "home": env("HOME"), "codex_home": env("CODEX_HOME"), "pacer_home": env("PACER_HOME"),
        "pacer_env": pacer,
    }));
    // `codex [-c key=value ...] app-server`: the subcommand is required, and
    // nothing may follow it.
    if args.last().map(String::as_str) != Some("app-server") {
        eprintln!("codex stub: app-server is required as the last argument");
        stub.log(json!({"refused": "app-server"}));
        return 1;
    }
    let code = stub.run();
    stub.log(json!({"exit": code}));
    code
}
