//! MCP catalog, validation and transport, shared by the native front door and parity drivers.
//!
//! The host supplies a backend implementing the existing tool semantics. This library
//! owns the public catalog, Zod-compatible input validation/transforms and MCP envelopes;
//! it performs no state writes or authorization itself. In grant mode the backend MUST
//! use the authenticated scoped service connection, never owner/in-process operations.
//! A backend receives tool names (not API operation names), after unknown-key stripping.
//! It must retain the per-connection driving lease and caller identity for its lifetime.
pub mod canvas;
mod json;
mod plugin_tools;
mod requests;
mod run_ops;
pub use run_ops::{question_operation, run_operation};
mod validation;
mod wire;

pub use json::{from_value, number as js_number, parse_json};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
};
pub use wire::{
    run_stdio, run_stdio_cancel_on_eof, stringify as stringify_json, stringify_backend_json,
};

pub type BackendFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;

pub type PluginToolsFuture<'a> = Pin<Box<dyn Future<Output = Vec<Value>> + Send + 'a>>;
pub type PluginCallFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Value, PluginRefusal>> + Send + 'a>>;

/// Why a plugin tool was not called.
pub struct PluginRefusal {
    pub message: String,
    pub hint: Option<String>,
}

/// Domain seam: return the structured tool value, or its user-facing error message.
/// Values/strings use the lossless JS encoding from `parse_json`. Serialize with
/// `stringify_json`; use `from_value` to encode native Rust-produced values.
/// Planner task summaries, direct strategy calls (including activeOk/who), injected
/// spawning, executor refusal and grant authorization remain backend responsibilities.
pub trait Backend: Send + Sync + 'static {
    /// Production backends remove environment credentials from every response,
    /// including validation failures that never reach an operation.
    fn sanitize_output(&self, _value: &mut Value) {}

    fn call(&self, name: &str, arguments: Value) -> BackendFuture<'_>;

    /// The plugin tools this session may call, as `{name, description, inputSchema}`. A backend that
    /// cannot say in time answers none: they must not hold up pacer's own.
    fn plugin_tools(&self) -> PluginToolsFuture<'_> {
        Box::pin(async { Vec::new() })
    }

    /// Call one plugin tool: its `{content, isError}`, or why it was not called.
    fn call_plugin_tool(&self, plugin: &str, tool: &str, _input: Value) -> PluginCallFuture<'_> {
        let name = format!("plugin__{plugin}__{tool}");
        Box::pin(async move {
            Err(PluginRefusal {
                message: format!("{name} is unavailable in this build"),
                hint: None,
            })
        })
    }

    /// Shared with the transport: cancellation is signalled before aborting the
    /// async task, so blocking workers observe it even before that task is dropped.
    fn call_cancellable(
        &self,
        name: &str,
        arguments: Value,
        _cancelled: Arc<AtomicBool>,
    ) -> BackendFuture<'_> {
        self.call(name, arguments)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Planner,
    Assistant,
    AssistantUnavailable,
    Grant,
    RunGrantRequired,
    RunGrant,
}

pub struct McpServer<B> {
    mode: Mode,
    version: String,
    tools: Vec<Value>,
    unavailable: Vec<String>,
    backend: B,
}

impl<B: Backend> McpServer<B> {
    pub fn new(
        mode: Mode,
        version: impl Into<String>,
        backend: B,
    ) -> Result<Self, serde_json::Error> {
        // Captured TS contracts; the cross-language suite checks every description and
        // schema against the live reference. No test fixtures are loaded at runtime.
        let catalog: Value = serde_json::from_str(include_str!("catalog.json"))?;
        let key = if mode == Mode::Planner {
            "planner"
        } else {
            "grant"
        };
        let tools = if mode == Mode::AssistantUnavailable {
            Vec::new()
        } else if mode == Mode::Assistant {
            serde_json::from_str(include_str!("assistant_catalog.json"))?
        } else if mode == Mode::RunGrantRequired {
            vec![
                json!({"name":"run_grant_required","description":"PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT; no other tools are available.","inputSchema":{"type":"object","properties":{},"$schema":"http://json-schema.org/draft-07/schema#"}}),
            ]
        } else if mode == Mode::RunGrant {
            serde_json::from_str(include_str!("run_catalog.json"))?
        } else {
            catalog[key].as_array().cloned().unwrap_or_default()
        };
        Ok(Self {
            mode,
            version: json::from_string(&version.into()),
            tools,
            unavailable: Vec::new(),
            backend,
        })
    }

    /// Runtime integrations hide tools whose owning slice is unavailable.
    pub fn retain_tools(&mut self, mut available: impl FnMut(&str) -> bool) {
        self.tools.retain(|tool| {
            let name = tool["name"].as_str().unwrap_or_default();
            let keep = available(name);
            if !keep {
                self.unavailable.push(name.to_owned());
            }
            keep
        });
    }

    /// Handle one JSON-RPC value. Notifications have no response. Input and output
    /// streams are deliberately supplied by the caller; this does not install a server.
    /// Requests use the lossless string representation from `parse_json` or
    /// `from_value`; serialize the returned value with `stringify_json` too.
    pub async fn handle(&self, request: Value) -> Option<Value> {
        self.handle_cancellable(request, Arc::default()).await
    }

    pub async fn handle_cancellable(
        &self,
        request: Value,
        cancelled: Arc<AtomicBool>,
    ) -> Option<Value> {
        let mut reply = self.handle_inner(request, cancelled).await;
        if let Some(value) = &mut reply {
            self.backend.sanitize_output(value);
        }
        reply
    }

    async fn handle_inner(&self, request: Value, cancelled: Arc<AtomicBool>) -> Option<Value> {
        let id = request.get("id");
        let method = request.get("method").and_then(Value::as_str);
        if !request.is_object()
            || request["jsonrpc"] != "2.0"
            || method.is_none()
            || id.is_some_and(|id| !id.is_string() && !id.is_number())
        {
            return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
        }
        let id = id?.clone();
        let params = &request["params"];
        if matches!(
            method,
            Some("initialize" | "tools/call" | "tools/list" | "ping")
        ) && let Some(error) =
            requests::validate(method.unwrap_or_default(), request.get("params"))
        {
            return Some(json!({"jsonrpc":"2.0","id":id,"error":error}));
        }
        let result = match method.unwrap_or_default() {
            "initialize" => {
                let requested = params["protocolVersion"].as_str().unwrap_or_default();
                let supported = [
                    "2025-11-25",
                    "2025-06-18",
                    "2025-03-26",
                    "2024-11-05",
                    "2024-10-07",
                ];
                let protocol = if supported.contains(&requested) {
                    requested
                } else {
                    supported[0]
                };
                json!({"protocolVersion":protocol,"capabilities":{"tools":{"listChanged":!matches!(self.mode,Mode::Assistant|Mode::AssistantUnavailable)}},"serverInfo":{"name":"pacer","version":self.version}})
            }
            "ping" => json!({}),
            "tools/list" => {
                let mut tools = self.tools.clone();
                if self.has_plugin_tools() {
                    tools.extend(self.backend.plugin_tools().await);
                }
                json!({"tools":tools})
            }
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Some(rpc_error(id, -32602, "Invalid tools/call params"));
                };
                self.call_tool(
                    name,
                    params
                        .get("arguments")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                    cancelled,
                )
                .await
            }
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    /// A planner's or an executor's session (`addPluginTools`); never an orchestrator's or the assistant's.
    fn has_plugin_tools(&self) -> bool {
        matches!(self.mode, Mode::Planner | Mode::Grant)
    }

    async fn call_tool(&self, name: &str, arguments: Value, cancelled: Arc<AtomicBool>) -> Value {
        // The TS assistant server passes arguments unchanged to the turn-scoped
        // service, which owns validation, scoping, redaction and effects.
        if matches!(self.mode, Mode::Assistant | Mode::AssistantUnavailable) {
            if self.mode == Mode::AssistantUnavailable {
                return structured(
                    json!({"error":"This assistant MCP server has no live grant."}),
                    true,
                );
            }
            if !self.tools.iter().any(|tool| tool["name"] == name) {
                return structured(json!({"error":format!("Unknown tool {name}.")}), true);
            }
            return match self
                .backend
                .call_cancellable(name, arguments, cancelled)
                .await
            {
                Ok(value) => structured(value, false),
                Err(error) => structured(json!({"error":error}), true),
            };
        }
        if self.has_plugin_tools()
            && let Some((plugin, tool)) = plugin_tools::split(name)
        {
            let answer = self.backend.call_plugin_tool(plugin, tool, arguments).await;
            return plugin_tools::result(plugin, answer);
        }
        if self.unavailable.iter().any(|tool| tool == name) {
            return structured(
                json!({"error":format!("unavailable: {name} is unavailable in this build")}),
                true,
            );
        }
        let Some(tool) = self.tools.iter().find(|t| t["name"] == name) else {
            return tool_error(format!("MCP error -32602: Tool {name} not found"));
        };
        let arguments = match validation::validate(self.mode, name, &tool["inputSchema"], arguments)
        {
            Ok(arguments) => arguments,
            Err(message) => {
                return tool_error(format!(
                    "MCP error -32602: Input validation error: Invalid arguments for tool {name}: {message}"
                ));
            }
        };
        if self.mode == Mode::RunGrantRequired {
            return structured(
                json!({"error":"PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT"}),
                true,
            );
        }
        match self
            .backend
            .call_cancellable(name, arguments, cancelled)
            .await
        {
            Ok(value) if name.starts_with("canvas_") => {
                let value = canvas::shape(name, value);
                let notice = canvas::finding_notice(&value);
                let mut result = structured(value.clone(), false);
                if let Some(notice) = notice {
                    let mut content = vec![json!({"type":"text","text":notice})];
                    content.extend(result["content"].as_array().into_iter().flatten().cloned());
                    result["content"] = json!(content);
                    result["structuredContent"]["notice"] = json!(notice);
                }
                result
            }
            Ok(value) => structured(value, false),
            Err(message)
                if matches!(self.mode, Mode::Grant | Mode::RunGrant)
                    || name.starts_with("strategy_")
                    || name.starts_with("canvas_")
                    || name == "dispatch_preview" =>
            {
                structured(json!({"error":message}), true)
            }
            Err(message) => tool_error(message),
        }
    }
}

fn structured(value: Value, error: bool) -> Value {
    let text = wire::stringify(&value, Some(1));
    let mut result = json!({"content":[{"type":"text","text":json::from_string(&text)}],"structuredContent":value});
    if error {
        result["isError"] = true.into();
    }
    result
}

fn tool_error(message: String) -> Value {
    json!({"content":[{"type":"text","text":message}],"isError":true})
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

/// Cancellation is a notification, scoped to this connection and an exact RPC id.
/// Invalid notifications never cancel a request (and never receive a response).
fn cancelled_request_id(request: &Value) -> Option<&Value> {
    if request["jsonrpc"] != "2.0"
        || request.get("id").is_some()
        || request["method"] != "notifications/cancelled"
    {
        return None;
    }
    request["params"]
        .get("requestId")
        .filter(|id| id.is_string() || id.is_number())
}
