//! Private direct process transport: no wrapper journal, inherited grants or output files.
use super::super::backend::{Delta, Fact, Outcome, TurnIo};
use pacer_agents::ask_profile::{self, Adapter};
use pacer_exec::driver::{
    AgentDriver, AgentEvent, Coverage, Dir, DriverState, JournalLine, PermissionProfile, TurnStatus,
};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

pub(super) fn error(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::PluginRefused, message)
}

/// Owns exactly the process group created for this call. Dropping a cancelled future cannot orphan it.
struct OwnedChild(Option<Child>);
impl OwnedChild {
    fn signal(&self, signal: nix::sys::signal::Signal) {
        if let Some(pid) = self
            .0
            .as_ref()
            .and_then(Child::id)
            .and_then(|p| i32::try_from(p).ok())
        {
            let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), signal);
        }
    }
    async fn stop(&mut self) {
        self.signal(nix::sys::signal::Signal::SIGTERM);
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.signal(nix::sys::signal::Signal::SIGKILL);
        if let Some(mut child) = self.0.take() {
            let _ = child.wait().await;
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.signal(nix::sys::signal::Signal::SIGKILL);
        if let Some(mut child) = self.0.take() {
            let _ = child.start_kill();
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}

pub(super) struct Pipe {
    child: OwnedChild,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    pub adapter: Adapter,
    profile: PermissionProfile,
    driver: Box<dyn AgentDriver>,
    fold: DriverState,
    sequence: u64,
    request: u64,
    pub healthy: bool,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub outcome: Outcome,
    pub ended: bool,
    pub io: Arc<dyn TurnIo>,
    capture: bool,
    text: String,
}

impl Pipe {
    pub fn spawn(
        argv: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Path,
        adapter: Adapter,
        profile: PermissionProfile,
        io: Arc<dyn TurnIo>,
    ) -> Result<Self, CoreError> {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .env_clear()
            .envs(env)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd.as_std_mut().process_group(0);
        let mut child = OwnedChild(Some(
            cmd.spawn()
                .map_err(|_| error("The assistant CLI could not be started."))?,
        ));
        let proc = child
            .0
            .as_mut()
            .ok_or_else(|| error("No assistant process."))?;
        let input = proc.stdin.take();
        let output = proc
            .stdout
            .take()
            .ok_or_else(|| error("No assistant output."))?;
        let driver: Box<dyn AgentDriver> = match adapter {
            Adapter::Claude => Box::new(pacer_agents::claude::ClaudeDriver::default()),
            Adapter::Codex => Box::new(pacer_agents::codex::CodexDriver::default()),
            Adapter::Acp => Box::new(pacer_agents::acp::AcpDriver::default()),
        };
        Ok(Self {
            child,
            input,
            output: BufReader::new(output),
            adapter,
            profile,
            driver,
            fold: DriverState::default(),
            sequence: 0,
            request: 0,
            healthy: false,
            session: None,
            turn: None,
            outcome: Outcome {
                coverage: "unknown".into(),
                ..Outcome::default()
            },
            ended: false,
            io,
            capture: false,
            text: String::new(),
        })
    }

    fn fold(&mut self, msg: &Value, dir: Dir) -> Result<(), CoreError> {
        self.sequence += 1;
        let events = self.driver.decode(
            &JournalLine {
                seq: self.sequence,
                dir,
                at: 0,
                msg: msg.clone(),
            },
            &mut self.fold,
        );
        for event in events {
            match event {
                AgentEvent::Usage {
                    tokens, coverage, ..
                } if self.capture => {
                    self.outcome.input = tokens.get("input").copied().unwrap_or(0);
                    self.outcome.output = tokens.get("output").copied().unwrap_or(0);
                    self.outcome.cache_read = tokens.get("cache_read").copied();
                    self.outcome.cache_write = tokens.get("cache_write").copied();
                    self.outcome.coverage = match coverage {
                        Coverage::Measured => "measured",
                        Coverage::Partial => "partial",
                        Coverage::Unknown => "unknown",
                    }
                    .into();
                }
                AgentEvent::TurnEnded { status, final_text } if self.capture => {
                    if !matches!(status, TurnStatus::Completed | TurnStatus::MaxTokens) {
                        return Err(error("The assistant CLI did not complete its answer."));
                    }
                    // S1 final_text is a bounded checkpoint (and Codex's last message only).
                    // Ask owns the complete streamed answer independently of that checkpoint.
                    self.outcome.message = if self.text.is_empty() {
                        let text = final_text.unwrap_or_default();
                        if text.len() > 256 * 1024 {
                            return Err(error("The assistant answer exceeded its limit."));
                        }
                        self.io.delta(Delta::Text, &text);
                        text
                    } else {
                        self.text.clone()
                    };
                    self.ended = true;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub async fn send(&mut self, msg: Value) -> Result<(), CoreError> {
        let mut line =
            serde_json::to_vec(&msg).map_err(|_| error("Invalid assistant protocol message."))?;
        line.push(b'\n');
        self.input
            .as_mut()
            .ok_or_else(|| error("The assistant input closed."))?
            .write_all(&line)
            .await
            .map_err(|_| error("The assistant input closed."))?;
        self.fold(&msg, Dir::In)
    }

    pub fn has_text(&self) -> bool {
        !self.text.is_empty()
    }

    pub fn capture(&mut self) {
        self.capture = true;
        self.text.clear();
        self.ended = false;
    }

    pub async fn next(&mut self) -> Result<Value, CoreError> {
        loop {
            let mut line = Vec::new();
            loop {
                let part = self
                    .output
                    .fill_buf()
                    .await
                    .map_err(|_| error("The assistant output closed."))?;
                if part.is_empty() {
                    return Err(error("The assistant exited without an answer."));
                }
                let end = part.iter().position(|b| *b == b'\n').map(|i| i + 1);
                let n = end.unwrap_or(part.len());
                if line.len() + n > 1024 * 1024 {
                    return Err(error("The assistant protocol line exceeded its limit."));
                }
                line.extend_from_slice(&part[..n]);
                self.output.consume(n);
                if end.is_some() {
                    break;
                }
            }
            let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if !msg.is_object() {
                continue;
            }
            self.io.protocol(&msg);
            // Hook lifecycle messages mean the CLI did not honor the ask profile.
            let kind = msg["type"].as_str().unwrap_or("");
            let subtype = msg["subtype"].as_str().unwrap_or("");
            if self.adapter == Adapter::Claude
                && (kind == "hook" || kind.starts_with("hook_") || subtype.starts_with("hook"))
            {
                self.io.fact(Fact::Permission {
                    tool: "claude:hook".into(),
                    allowed: false,
                });
                return Err(CoreError::new(
                    Code::NotAllowed,
                    "Claude ran a hook in ask mode.",
                ));
            }
            self.fold(&msg, Dir::Out)?;
            if let Some((reply, tool, allowed)) = ask_profile::respond(
                self.adapter,
                &msg,
                &self.profile,
                self.healthy && self.capture && !self.ended,
            ) {
                self.io.fact(Fact::Permission { tool, allowed });
                self.send(reply).await?;
                continue;
            }
            if self.capture {
                let delta = match self.adapter {
                    Adapter::Codex if msg["method"] == "item/agentMessage/delta" => {
                        msg["params"]["delta"].as_str()
                    }
                    Adapter::Acp
                        if msg["params"]["update"]["sessionUpdate"] == "agent_message_chunk" =>
                    {
                        msg["params"]["update"]["content"]["text"].as_str()
                    }
                    Adapter::Claude
                        if msg["type"] == "stream_event"
                            && msg["event"]["delta"]["type"] == "text_delta" =>
                    {
                        msg["event"]["delta"]["text"].as_str()
                    }
                    _ => None,
                };
                if let Some(text) = delta {
                    if self.text.len() + text.len() > 256 * 1024 {
                        return Err(error("The assistant answer exceeded its limit."));
                    }
                    self.text.push_str(text);
                    self.io.delta(Delta::Text, text);
                }
            }
            if self.capture && self.adapter == Adapter::Claude && msg["type"] == "assistant" {
                let whole = msg["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<String>();
                let extra = if whole.starts_with(&self.text) {
                    &whole[self.text.len()..]
                } else if self.text.ends_with(&whole) {
                    ""
                } else {
                    &whole
                };
                if self.text.len() + extra.len() > 256 * 1024 {
                    return Err(error("The assistant answer exceeded its limit."));
                }
                self.io.delta(Delta::Text, extra);
                self.text.push_str(extra);
            }
            if self.adapter == Adapter::Codex && msg["method"] == "turn/started" {
                self.turn = msg["params"]["turn"]["id"].as_str().map(str::to_owned);
            }
            return Ok(msg);
        }
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, CoreError> {
        self.request += 1;
        let id = format!("ask-{}", self.request);
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        tokio::time::timeout(
            Duration::from_secs(if method == "session/prompt" { 120 } else { 10 }),
            async {
                loop {
                    let msg = self.next().await?;
                    if msg["id"] != id || msg.get("method").is_some() {
                        continue;
                    }
                    if msg.get("error").is_some() {
                        return Err(error("The assistant CLI refused the protocol request."));
                    }
                    return Ok(msg["result"].clone());
                }
            },
        )
        .await
        .map_err(|_| error("The assistant CLI did not answer the protocol request."))?
    }

    pub async fn stop(&mut self, interrupted: bool) {
        if interrupted {
            let msg = match self.adapter {
                Adapter::Claude => pacer_agents::claude::control_request(
                    "ask-interrupt",
                    json!({"subtype":"interrupt"}),
                ),
                Adapter::Codex => {
                    json!({"id":"ask-interrupt","method":"turn/interrupt","params":{"threadId":self.session,"turnId":self.turn}})
                }
                Adapter::Acp => {
                    json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}})
                }
            };
            let _ = tokio::time::timeout(Duration::from_millis(100), self.send(msg)).await;
        }
        self.healthy = false;
        self.input.take();
        self.child.stop().await;
    }
}
