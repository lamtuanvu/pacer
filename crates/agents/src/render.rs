//! A text rendering of `protocol.jsonl` for `task.log` and the log follow stream (W8, R54).
//!
//! The journal holds every message in both directions. The log shows what the agent said and did:
//! assistant text, tool calls and their results, and errors. Lines pacer wrote to the agent are
//! left out. Rendering is a pure function of the lines it is given, so a chunk read at a byte
//! offset renders the same whatever was read before it. Each driver's message set is read the way
//! its `decode` reads it; an unknown driver gets one clipped JSON line per message.
//!
//! The streaming deltas (Claude `stream_event`, Codex `item/agentMessage/delta`) are not
//! rendered: the completed message that follows carries the whole text.

use crate::{acp, claude, codex};
use pacer_exec::driver::{Dir, JournalLine};
use serde_json::Value;

const ARG_MAX: usize = 200;
const RESULT_MAX: usize = 400;

/// Renders journal lines in order. Agent text that does not end in a newline (ACP chunks) stays
/// open within a page, and the next non-text line starts on a fresh line.
pub struct Renderer<'a> {
    driver: &'a str,
    out: String,
}

impl<'a> Renderer<'a> {
    pub fn new(driver: &'a str) -> Self {
        Self {
            driver,
            out: String::new(),
        }
    }

    pub fn push(&mut self, line: &JournalLine) {
        match (self.driver, line.dir) {
            (claude::DRIVER_ID, Dir::Out) => self.claude(&line.msg),
            (codex::DRIVER_ID, Dir::Out) => self.codex(&line.msg),
            (acp::DRIVER_ID, Dir::Out) => self.acp(&line.msg),
            (claude::DRIVER_ID | codex::DRIVER_ID | acp::DRIVER_ID, Dir::In) => {}
            (_, Dir::Out) => self.note(&clip(&line.msg.to_string(), RESULT_MAX)),
            (_, Dir::In) => {}
        }
    }

    /// The page's text. A page that ends inside an open text line is closed with a newline, so
    /// the next page never continues it: reads at any offsets never glue two lines together.
    pub fn finish(mut self) -> String {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.out
    }

    /// Verbatim agent text.
    fn text(&mut self, text: &str) {
        self.out.push_str(text);
    }

    /// One whole line: it starts on a fresh line and ends with a newline.
    fn note(&mut self, text: &str) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// Agent text ending in a newline, so the next line is never glued to it.
    fn message(&mut self, text: &str) {
        self.note(text.trim_end_matches('\n'));
    }

    fn claude(&mut self, msg: &Value) {
        if let Some(raw) = str_of(msg, "_raw") {
            return self.note(&clip(raw, RESULT_MAX));
        }
        match str_of(msg, "type") {
            Some("assistant") => {
                let sub = msg.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
                for block in blocks(msg) {
                    match str_of(block, "type") {
                        Some("text") => {
                            if let Some(text) = str_of(block, "text").filter(|t| !t.is_empty()) {
                                let prefix = if sub { "[subagent] " } else { "" };
                                self.message(&format!("{prefix}{text}"));
                            }
                        }
                        Some("tool_use") => {
                            let name = str_of(block, "name").unwrap_or("tool");
                            let arg = block.get("input").map(tool_arg).unwrap_or_default();
                            self.tool(name, &arg);
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for block in blocks(msg) {
                    if str_of(block, "type") == Some("tool_result") {
                        let failed = block.get("is_error").and_then(Value::as_bool) == Some(true);
                        let text = block.get("content").map(content_text).unwrap_or_default();
                        self.result(failed, &text);
                    }
                }
            }
            Some("result") => {
                let failed = msg.get("is_error").and_then(Value::as_bool) == Some(true)
                    || str_of(msg, "subtype").is_some_and(|s| s != "success");
                if failed {
                    let why = str_of(msg, "result").or_else(|| str_of(msg, "subtype"));
                    self.note(&format!(
                        "[error] {}",
                        clip(why.unwrap_or("failed"), RESULT_MAX)
                    ));
                }
            }
            Some("system") if str_of(msg, "subtype") == Some("api_retry") => {
                self.note("[retry] the API call is being retried");
            }
            _ => {}
        }
    }

    fn codex(&mut self, msg: &Value) {
        if let Some(raw) = str_of(msg, "_raw") {
            return self.note(&clip(raw, RESULT_MAX));
        }
        let params = msg.get("params").unwrap_or(&Value::Null);
        match str_of(msg, "method") {
            Some("item/completed") => self.codex_item(params.get("item").unwrap_or(&Value::Null)),
            Some("error") => {
                let message = clip(
                    params
                        .get("error")
                        .and_then(|e| str_of(e, "message"))
                        .unwrap_or("error"),
                    RESULT_MAX,
                );
                let retry = params.get("willRetry").and_then(Value::as_bool) == Some(true);
                self.note(&format!(
                    "[{}] {message}",
                    if retry { "retry" } else { "error" }
                ));
            }
            Some("turn/completed") => {
                let turn = params.get("turn").unwrap_or(&Value::Null);
                if str_of(turn, "status") == Some("failed") {
                    let message = turn
                        .get("error")
                        .and_then(|e| str_of(e, "message"))
                        .unwrap_or("the turn failed");
                    self.note(&format!("[error] {}", clip(message, RESULT_MAX)));
                }
            }
            _ => {}
        }
    }

    fn codex_item(&mut self, item: &Value) {
        match str_of(item, "type") {
            Some("agentMessage") => {
                if let Some(text) = str_of(item, "text").filter(|t| !t.is_empty()) {
                    self.message(text);
                }
            }
            Some("commandExecution") => {
                self.tool(
                    "shell",
                    &clip(str_of(item, "command").unwrap_or(""), ARG_MAX),
                );
                if let Some(code) = item.get("exitCode").and_then(Value::as_i64) {
                    let output = str_of(item, "aggregatedOutput").unwrap_or("");
                    self.result(code != 0, &format!("exit {code} {output}"));
                }
            }
            Some("mcpToolCall") => {
                let name = format!(
                    "{}/{}",
                    str_of(item, "server").unwrap_or("mcp"),
                    str_of(item, "tool").unwrap_or("tool")
                );
                self.tool(&name, "");
            }
            Some("fileChange") => {
                let paths: Vec<&str> = item
                    .get("changes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|c| str_of(c, "path"))
                    .collect();
                self.tool("fileChange", &clip(&paths.join(" "), ARG_MAX));
            }
            Some("webSearch") => {
                self.tool(
                    "webSearch",
                    &clip(str_of(item, "query").unwrap_or(""), ARG_MAX),
                );
            }
            Some(
                kind @ ("dynamicToolCall"
                | "collabAgentToolCall"
                | "imageView"
                | "local_shell_call"
                | "apply_patch"
                | "mcp_tool_call"
                | "web_search_call"),
            ) => self.tool(kind, ""),
            _ => {}
        }
    }

    fn acp(&mut self, msg: &Value) {
        if let Some(raw) = str_of(msg, "_raw") {
            return self.note(&clip(raw, RESULT_MAX));
        }
        if str_of(msg, "method") == Some("session/update") {
            let update = msg
                .get("params")
                .and_then(|p| p.get("update"))
                .unwrap_or(&Value::Null);
            match str_of(update, "sessionUpdate") {
                Some("agent_message_chunk") => {
                    if let Some(text) = update
                        .get("content")
                        .filter(|c| str_of(c, "type") == Some("text"))
                        .and_then(|c| str_of(c, "text"))
                    {
                        self.text(text);
                    }
                }
                Some("tool_call") => {
                    let title = str_of(update, "title").unwrap_or("tool");
                    let kind = str_of(update, "kind").map(|k| format!("({k})"));
                    self.tool(title, kind.as_deref().unwrap_or(""));
                }
                Some("tool_call_update") => {
                    let status = str_of(update, "status").unwrap_or("");
                    if matches!(status, "completed" | "failed") {
                        let body = update.get("content").map(content_text).unwrap_or_default();
                        self.result(status == "failed", &format!("{status} {body}"));
                    }
                }
                Some("plan") => {
                    let steps: Vec<&str> = update
                        .get("entries")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|e| str_of(e, "content"))
                        .collect();
                    self.note(&format!("[plan] {}", clip(&steps.join("; "), RESULT_MAX)));
                }
                _ => {}
            }
        } else if let Some(reason) = msg
            .get("result")
            .and_then(|r| str_of(r, "stopReason"))
            .filter(|r| *r != "end_turn")
        {
            self.note(&format!("[stop] {reason}"));
        } else if msg
            .get("result")
            .is_some_and(|r| r.get("stopReason").is_some())
            && !self.out.is_empty()
            && !self.out.ends_with('\n')
        {
            self.out.push('\n');
        }
    }

    fn tool(&mut self, name: &str, arg: &str) {
        if arg.is_empty() {
            self.note(&format!("[tool] {name}"));
        } else {
            self.note(&format!("[tool] {name} {arg}"));
        }
    }

    fn result(&mut self, failed: bool, text: &str) {
        let tag = if failed { "result error" } else { "result" };
        let text = clip(text, RESULT_MAX);
        if text.is_empty() {
            self.note(&format!("[{tag}]"));
        } else {
            self.note(&format!("[{tag}] {text}"));
        }
    }
}

/// Renders `lines` for `driver` (a `launch.json` driver id).
pub fn render<'a>(driver: &str, lines: impl IntoIterator<Item = &'a JournalLine>) -> String {
    let mut renderer = Renderer::new(driver);
    for line in lines {
        renderer.push(line);
    }
    renderer.finish()
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn blocks(msg: &Value) -> impl Iterator<Item = &Value> {
    msg.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The text of a tool result or an ACP content list: a string, or the `text` of each part.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().map(content_text).collect::<Vec<_>>().join(" "),
        Value::Object(o) => o
            .get("text")
            .map(content_text)
            .or_else(|| o.get("content").map(content_text))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The argument worth showing for a tool input: a command, a path or a pattern, else the JSON.
fn tool_arg(input: &Value) -> String {
    for key in ["command", "file_path", "path", "pattern", "url", "query"] {
        if let Some(text) = str_of(input, key) {
            return clip(text, ARG_MAX);
        }
    }
    match input {
        Value::Object(o) if o.is_empty() => String::new(),
        Value::Null => String::new(),
        other => clip(&other.to_string(), ARG_MAX),
    }
}

/// One line of at most `max` characters, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() <= max {
        return flat.to_owned();
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push_str("...");
    cut
}

#[cfg(test)]
mod tests;
