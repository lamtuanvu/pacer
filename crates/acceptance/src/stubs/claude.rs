//! The protocol-speaking `claude` stub: a fake Claude Code that speaks the
//! stream-json control protocol the Claude driver uses (`pacer-agents`), so
//! no test ever runs the real CLI or reads a real `~/.claude`.
//!
//! The `pacer-stub-claude` binary plays a [`Scenario`] read from
//! `PACER_STUB_CLAUDE_SCENARIO` and appends what it saw to `PACER_STUB_LOG`
//! (argv, the directories it was given, every stdin message and every
//! permission decision), one JSON object per line.
//!
//! Protocol as recorded from Claude Code 2.1.332: `initialize` is answered at
//! once; `system/init` comes with the first `user` message; each turn ends
//! with `result`; stdin end-of-file ends the session (after any background
//! work the scenario plays).
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

pub const SCENARIO_ENV: &str = "PACER_STUB_CLAUDE_SCENARIO";
pub const LOG_ENV: &str = "PACER_STUB_LOG";
/// How long the stub waits for an answer before it gives up (exit 3).
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// One thing the stub does inside a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// Write the value as one line.
    Emit(Value),
    /// An `assistant` message with one text block.
    Text(String),
    /// A `can_use_tool` request; waits for pacer's answer, then reports the
    /// tool result (an error result for a denial).
    Tool {
        name: String,
        input: Value,
    },
    /// An inbound control request of an unknown subtype (drift); waits for
    /// pacer's answer.
    Control(String),
    /// `system/api_retry`.
    Retry {
        error: String,
        delay_ms: u64,
    },
    Sleep(u64),
    /// Blocks until an `interrupt` arrives; the turn then ends interrupted.
    WaitInterrupt,
    WriteFile {
        path: String,
        text: String,
    },
    Result {
        text: String,
        is_error: bool,
        subtype: String,
    },
}

impl Act {
    pub fn text(text: &str) -> Self {
        Self::Text(text.into())
    }
    pub fn tool(name: &str, input: Value) -> Self {
        Self::Tool {
            name: name.into(),
            input,
        }
    }
    pub fn ok(text: &str) -> Self {
        Self::Result {
            text: text.into(),
            is_error: false,
            subtype: "success".into(),
        }
    }
    pub fn error(text: &str) -> Self {
        Self::Result {
            text: text.into(),
            is_error: true,
            subtype: "success".into(),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Emit(v) => json!({"emit": v}),
            Self::Text(t) => json!({"text": t}),
            Self::Tool { name, input } => json!({"tool": name, "input": input}),
            Self::Control(subtype) => json!({"control": subtype}),
            Self::Retry { error, delay_ms } => json!({"retry": error, "delay_ms": delay_ms}),
            Self::Sleep(ms) => json!({"sleep_ms": ms}),
            Self::WaitInterrupt => json!({"wait_interrupt": true}),
            Self::WriteFile { path, text } => json!({"write_file": {"path": path, "text": text}}),
            Self::Result {
                text,
                is_error,
                subtype,
            } => json!({"result": {"text": text, "is_error": is_error, "subtype": subtype}}),
        }
    }
}

/// What the stub does for a whole run.
#[derive(Debug, Clone, PartialEq)]
pub struct Scenario {
    /// `claude_code_version` in `system/init`.
    pub version: String,
    /// `capabilities` in `system/init` and the `initialize` response; `None`
    /// omits the field (as the 2.1.332 recording does).
    pub capabilities: Option<Vec<String>>,
    pub model: String,
    /// One list per `user` message, in order. A turn past the list answers
    /// "ok".
    pub turns: Vec<Vec<Act>>,
    /// Played after stdin reaches end-of-file (background work).
    pub after_close: Vec<Act>,
    /// Exit after the last scripted turn instead of waiting for end-of-file.
    pub exit_after_turns: bool,
    /// Never exit after end-of-file (the grace must cut it off).
    pub hang: bool,
    pub exit_code: i32,
    /// Answer `initialize` with an error.
    pub refuse_initialize: bool,
    /// Wait this long after the first user message before `system/init`.
    pub init_delay_ms: u64,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            version: "2.1.332".into(),
            capabilities: None,
            model: "claude-opus-5-5".into(),
            turns: vec![],
            after_close: vec![],
            exit_after_turns: false,
            hang: false,
            exit_code: 0,
            refuse_initialize: false,
            init_delay_ms: 0,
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
                Act::ok(text),
            ]],
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        let acts = |list: &[Act]| Value::Array(list.iter().map(Act::to_json).collect());
        json!({
            "version": self.version,
            "capabilities": self.capabilities,
            "model": self.model,
            "turns": self.turns.iter().map(|t| acts(t)).collect::<Vec<_>>(),
            "after_close": acts(&self.after_close),
            "exit_after_turns": self.exit_after_turns,
            "hang": self.hang,
            "exit": self.exit_code,
            "refuse_initialize": self.refuse_initialize,
            "init_delay_ms": self.init_delay_ms,
        })
    }
}

enum Input {
    Line(Value),
    Eof,
}

struct Stub {
    mcp: Value,
    scenario: Value,
    log: Option<std::fs::File>,
    out: std::io::Stdout,
    rx: Receiver<Input>,
    session: String,
    mode: String,
    cwd: String,
    requests: u64,
    eof: bool,
}

/// Why a turn stopped early.
enum Stop {
    Interrupted,
    Eof,
    Timeout,
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let eq = format!("{name}=");
    args.iter().enumerate().find_map(|(i, a)| {
        if a == name {
            args.get(i + 1).cloned()
        } else {
            a.strip_prefix(&eq).map(str::to_string)
        }
    })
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

    fn respond(&mut self, request_id: &Value, response: Value) {
        self.emit(json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": request_id, "response": response}}));
    }

    /// The next stdin message, logged. `None` at end-of-file or timeout.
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

    /// Handles a control request that may arrive at any time. Returns true
    /// for an interrupt.
    fn control(&mut self, msg: &Value) -> bool {
        let id = msg.get("request_id").cloned().unwrap_or(Value::Null);
        match msg["request"]["subtype"].as_str().unwrap_or("") {
            "initialize" => {
                if self.scenario["refuse_initialize"] == true {
                    self.emit(json!({"type": "control_response", "response": {
                        "subtype": "error", "request_id": id, "error": "initialize refused by the stub"}}));
                } else {
                    let mut body = json!({"commands": [], "models": self.scenario.get("ask_models").cloned().unwrap_or(json!([])), "account": {}});
                    if let Some(caps) = self.scenario.get("capabilities").filter(|c| !c.is_null()) {
                        body["capabilities"] = caps.clone();
                    }
                    self.respond(&id, body);
                }
                false
            }
            "mcp_status" if self.scenario["ask"] == true => {
                let tools = super::ask::tool_names();
                self.respond(&id, json!({"mcpServers":[{"name":"pacer","status":if self.scenario["ask_unhealthy"] == true || !super::ask::valid_mcp(&self.mcp) {"failed"} else {"connected"},"tools":tools}]}));
                false
            }
            "get_context_usage" if self.scenario["ask"] == true => {
                if let Some(ms) = self.scenario["ask_context_delay_ms"].as_u64() {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                self.respond(
                    &id,
                    self.scenario
                        .get("ask_context")
                        .cloned()
                        .unwrap_or(json!({"totalTokens":160,"maxTokens":200000})),
                );
                false
            }
            "interrupt" => {
                self.respond(&id, json!({}));
                true
            }
            _ => {
                self.respond(&id, json!({}));
                false
            }
        }
    }

    fn init(&mut self) {
        if let Some(ms) = self.scenario["init_delay_ms"].as_u64().filter(|m| *m > 0) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let mut init = json!({
            "type": "system", "subtype": "init", "cwd": self.cwd, "session_id": self.session,
            "tools": ["Bash", "Read", "Write", "Edit", "AskUserQuestion"], "mcp_servers": [],
            "model": self.scenario["model"], "permissionMode": self.mode, "slash_commands": [],
            "skills": [], "claude_code_version": self.scenario["version"], "plugins": [],
        });
        if let Some(caps) = self.scenario.get("capabilities").filter(|c| !c.is_null()) {
            init["capabilities"] = caps.clone();
        }
        if self.scenario["ask"] == true {
            let no_tools = std::env::args().any(|a| a == "--mcp-config={\"mcpServers\":{}}");
            init["tools"] = if no_tools {
                json!([])
            } else {
                json!(
                    super::ask::tool_names()
                        .iter()
                        .map(|t| format!("mcp__pacer__{t}"))
                        .collect::<Vec<_>>()
                )
            };
            init["mcp_servers"] = if no_tools {
                json!([])
            } else {
                json!([{"name":"pacer","status":"connected"}])
            };
            if let Some(patch) = self.scenario["ask_init_patch"].as_object()
                && let Some(init) = init.as_object_mut()
            {
                init.extend(patch.clone());
            }
        }
        self.emit(init);
    }

    fn result(&mut self, text: &str, is_error: bool, subtype: &str) {
        let session = self.session.clone();
        self.emit(json!({
            "type": "result", "subtype": subtype, "is_error": is_error, "result": text,
            "session_id": session, "num_turns": 1, "total_cost_usd": 0.0125,
            "usage": {"input_tokens": 120, "output_tokens": 40, "cache_read_input_tokens": 7,
                      "cache_creation_input_tokens": 9},
        }));
    }

    /// Waits for the answer to `request_id`, serving control requests
    /// meanwhile.
    fn await_answer(&mut self, request_id: &str) -> Result<Value, Stop> {
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Stop::Timeout);
            }
            let msg = self.next(left)?;
            match msg["type"].as_str() {
                Some("control_response")
                    if msg["response"]["request_id"].as_str() == Some(request_id) =>
                {
                    return Ok(msg["response"].clone());
                }
                Some("control_request") if self.control(&msg) => {
                    return Err(Stop::Interrupted);
                }
                _ => {}
            }
        }
    }

    fn act(&mut self, act: &Value) -> Result<(), Stop> {
        let session = self.session.clone();
        if let Some(v) = act.get("emit") {
            self.emit(v.clone());
        } else if let Some(t) = act.get("text").and_then(Value::as_str) {
            self.emit(json!({"type": "assistant", "session_id": session,
                "message": {"role": "assistant", "content": [{"type": "text", "text": t}]}}));
        } else if let Some(tool) = act.get("tool").and_then(Value::as_str) {
            self.requests += 1;
            let id = format!("req-{}", self.requests);
            let tool_use = format!("tu-{}", self.requests);
            self.emit(
                json!({"type": "control_request", "request_id": id, "request": {
                "subtype": "can_use_tool", "tool_name": tool, "tool_use_id": tool_use,
                "input": act.get("input").cloned().unwrap_or(json!({}))}}),
            );
            let answer = self.await_answer(&id)?;
            self.log(json!({"decision": {"tool": tool, "answer": answer}}));
            let body = &answer["response"];
            let allowed = answer["subtype"] == "success" && body["behavior"] == "allow";
            if allowed && self.scenario["ask"] == true {
                let result = super::ask::call_mcp(&self.mcp);
                self.log(json!({"mcp_result":result}));
            }
            let content = if allowed {
                body.get("updatedInput")
                    .cloned()
                    .unwrap_or(json!({}))
                    .to_string()
            } else {
                body["message"].as_str().unwrap_or("denied").to_string()
            };
            self.emit(
                json!({"type": "user", "session_id": session, "message": {"role": "user",
                "content": [{"type": "tool_result", "tool_use_id": tool_use,
                             "is_error": !allowed, "content": content}]}}),
            );
        } else if let Some(subtype) = act.get("control").and_then(Value::as_str) {
            self.requests += 1;
            let id = format!("req-{}", self.requests);
            self.emit(json!({"type": "control_request", "request_id": id,
                "request": {"subtype": subtype}}));
            let answer = self.await_answer(&id)?;
            self.log(json!({"decision": {"control": subtype, "answer": answer}}));
        } else if let Some(error) = act.get("retry").and_then(Value::as_str) {
            self.emit(
                json!({"type": "system", "subtype": "api_retry", "attempt": 1,
                "max_retries": 10, "retry_delay_ms": act["delay_ms"], "error_status": 429,
                "error": error, "session_id": session}),
            );
        } else if let Some(ms) = act.get("sleep_ms").and_then(Value::as_u64) {
            let end = Instant::now() + Duration::from_millis(ms);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                match self.next(left) {
                    Ok(msg) if msg["type"] == "control_request" => {
                        if self.control(&msg) {
                            return Err(Stop::Interrupted);
                        }
                    }
                    Ok(_) | Err(Stop::Timeout) => {}
                    // Background work keeps running after end-of-file.
                    Err(Stop::Eof) => std::thread::sleep(left),
                    Err(stop) => return Err(stop),
                }
            }
        } else if act.get("wait_interrupt").is_some() {
            loop {
                let msg = self.next(ANSWER_WITHIN)?;
                if msg["type"] == "control_request" && self.control(&msg) {
                    return Err(Stop::Interrupted);
                }
            }
        } else if let Some(file) = act.get("write_file") {
            let path = file["path"].as_str().unwrap_or("out.txt");
            let _ = std::fs::write(path, file["text"].as_str().unwrap_or(""));
        } else if let Some(r) = act.get("result") {
            let text = r["text"].as_str().unwrap_or("").to_string();
            let subtype = r["subtype"].as_str().unwrap_or("success").to_string();
            self.result(&text, r["is_error"] == true, &subtype);
        }
        Ok(())
    }

    fn play(&mut self, acts: &[Value]) -> Result<(), Stop> {
        for act in acts {
            self.act(act)?;
        }
        Ok(())
    }

    fn turn(&mut self, index: usize) -> Result<(), Stop> {
        if index == 0 {
            self.init();
        }
        let acts = self.scenario["turns"]
            .get(index)
            .and_then(Value::as_array)
            .cloned();
        match acts {
            Some(acts) => match self.play(&acts) {
                Err(Stop::Interrupted) => {
                    self.result("", true, "error_during_execution");
                    Ok(())
                }
                other => other,
            },
            None => {
                self.act(&json!({"text": "ok"}))?;
                self.result("ok", false, "success");
                Ok(())
            }
        }
    }

    fn run(&mut self) -> i32 {
        let code = self.scenario["exit"].as_i64().unwrap_or(0) as i32;
        let scripted = self.scenario["turns"].as_array().map_or(0, Vec::len);
        let mut turns = 0usize;
        loop {
            let msg = match self.next(Duration::from_secs(3600)) {
                Ok(msg) => msg,
                Err(Stop::Timeout) => continue,
                Err(_) => break,
            };
            match msg["type"].as_str() {
                Some("control_request") => {
                    self.control(&msg);
                }
                Some("user") => {
                    // A resume the CLI refuses as a run does: the error result names the
                    // session, and the process exits non-zero.
                    if self.scenario["refuse_resume_session"] == true
                        && let Some(id) = flag(&std::env::args().collect::<Vec<_>>(), "--resume")
                    {
                        let session = self.session.clone();
                        self.emit(json!({
                            "type": "result", "subtype": "error_during_execution",
                            "is_error": true, "session_id": session, "num_turns": 0,
                            "errors": [format!("No conversation found with session ID: {id}")],
                        }));
                        return 1;
                    }
                    if self.scenario["ask_refuse_resume"] == true
                        && std::env::args().any(|a| a.starts_with("--resume"))
                    {
                        self.result("Resume rejected by CLI", true, "error_during_execution");
                        continue;
                    }
                    match self.turn(turns) {
                        Ok(()) | Err(Stop::Interrupted) => {}
                        Err(Stop::Eof) => break,
                        Err(Stop::Timeout) => return 3,
                    }
                    turns += 1;
                    if self.scenario["exit_after_turns"] == true && turns >= scripted {
                        return code;
                    }
                }
                _ => {}
            }
        }
        // End of input: background work, then exit (or hang).
        let after = self.scenario["after_close"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let _ = self.play(&after);
        if self.scenario["hang"] == true {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        code
    }
}

const REQUIRED: [(&str, Option<&str>); 6] = [
    ("-p", None),
    ("--input-format", Some("stream-json")),
    ("--output-format", Some("stream-json")),
    ("--verbose", None),
    ("--permission-prompt-tool", Some("stdio")),
    ("--permission-mode", None),
];

/// The host's native-control canary (`pacer dispatch probe`): the service runs `claude -p ...
/// --settings <file> <prompt>` with `PACER_CANARY_MARKER` set and reads the stream. The stub does
/// what the real CLI does with the strict settings: it runs the `PreToolUse` hook command of the
/// native subagent tool with the tool call on stdin, and reports the denial only when the hook
/// (the real `pacer guard`) denied. Without the hook the tool "runs", so nothing certifies.
fn canary(args: &[String]) -> Option<i32> {
    std::env::var("PACER_CANARY_MARKER").ok()?;
    let settings: Value = std::fs::read_to_string(flag(args, "--settings")?)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())?;
    let prompt = args.last().cloned().unwrap_or_default();
    let tool = if prompt.contains("Invoke the Task") {
        "Task"
    } else {
        "Agent"
    };
    let hook = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str();
    let denied = hook.is_some_and(|command| {
        let call = json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": {}});
        let Ok(mut child) = std::process::Command::new("/bin/sh")
            .args(["-c", command])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(call.to_string().as_bytes());
        }
        child
            .wait_with_output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"deny\""))
    });
    let body = if denied {
        "pacer: native subagents are blocked for this managed attempt"
    } else {
        "the subagent ran"
    };
    for line in [
        json!({"type": "system", "subtype": "init", "tools": [tool, "Bash"]}),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1", "name": tool}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "u1", "is_error": denied, "content": body}]}}),
    ] {
        println!("{line}");
    }
    Some(0)
}

/// The stub's entry point; returns the exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let scenario: Value = std::env::var(SCENARIO_ENV)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| Scenario::default().to_json());
    if super::ask::version(&scenario, "2.1.332") {
        return 0;
    }
    if let Some(code) = canary(&args) {
        return code;
    }
    let log = std::env::var(LOG_ENV).ok().and_then(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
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
        mcp: super::ask::claude_mcp(&args, &scenario),
        session: flag(&args, "--session-id")
            .or_else(|| flag(&args, "--resume"))
            .unwrap_or_else(|| "00000000-0000-4000-8000-000000000000".into()),
        mode: flag(&args, "--permission-mode").unwrap_or_default(),
        scenario,
        log,
        out: std::io::stdout(),
        rx,
        cwd: cwd.clone(),
        requests: 0,
        eof: false,
    };
    let env = |k: &str| std::env::var(k).ok();
    if stub.scenario["ask"] == true {
        stub.log(json!({"ask_snapshot":super::ask::snapshot()}));
    }
    stub.log(json!({
        "argv": args, "cwd": cwd, "home": env("HOME"),
        "claude_config_dir": env("CLAUDE_CONFIG_DIR"), "pacer_home": env("PACER_HOME"),
        "enforcement_mode": env("PACER_ENFORCEMENT_MODE"),
        "failure_marker": env("PACER_GUARD_FAILURE_MARKER"),
        "enforcement_token": env("PACER_ENFORCEMENT_TOKEN").is_some(),
    }));
    for (name, value) in REQUIRED {
        let ok = match value {
            None if name == "--permission-mode" => flag(&args, name).is_some(),
            None => args.iter().any(|a| a == name),
            Some(v) => flag(&args, name).as_deref() == Some(v),
        };
        if !ok {
            eprintln!("claude stub: {name} {} is required", value.unwrap_or(""));
            stub.log(json!({"refused": name}));
            return 1;
        }
    }
    let code = stub.run();
    stub.log(json!({"exit": code}));
    code
}
