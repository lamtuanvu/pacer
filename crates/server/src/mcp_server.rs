//! Native stdio MCP front door. Each connection owns its caller identity.
#![allow(clippy::result_large_err)]
use crate::{caller_role, caller_role::Ports, native};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_mcp::{Backend, BackendFuture, McpServer, Mode, from_value};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

pub struct NativeBackend {
    ctx: Ctx,
    instance: String,
    assistant: bool,
    status: Arc<pacer_status::compute::StatusRuntime>,
}

impl NativeBackend {
    pub fn new(mut ctx: Ctx) -> Self {
        // Authentication assertions belong to the HTTP door, never inherited env.
        ctx.env.remove(native::msg_ops::CALLER_AUTH_ENV);
        // The normal planner environment takes precedence over the MCP fallback.
        if ![
            "PACER_PLANNER_SESSION",
            "CLAUDECODE",
            "CODEX_THREAD_ID",
            "CODEX_SANDBOX",
        ]
        .iter()
        .any(|key| ctx.env.get(*key).is_some_and(|v| !v.is_empty()))
        {
            ctx.env.insert("PACER_PLANNER_SESSION".into(), "mcp".into());
        }
        Self {
            ctx,
            instance: uuid::Uuid::new_v4().to_string(),
            assistant: false,
            status: native::status_runtime::build(pacer_status::readers::BuiltinDoor::new()),
        }
    }

    async fn canvas(
        &self,
        ctx: &Ctx,
        name: &str,
        arguments: Value,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, CoreError> {
        let (op, params) = pacer_mcp::canvas::request(name, arguments)
            .map_err(|e| CoreError::new(Code::InvalidInput, e))?;
        let timeout = if op == "canvas.comment.wait" {
            params["timeout_s"].as_u64().unwrap_or(600) + 30
        } else if op == "canvas.check.run" {
            180
        } else {
            30
        };
        let run = async {
            if let Some(token) = ctx.env.get("PACER_WORK_GRANT").filter(|v| !v.is_empty()) {
                return scoped_call(ctx, token, op, params).await;
            }
            let ports = caller_role::StoreCaller {
                ctx,
                cwd: std::env::current_dir().unwrap_or_default(),
            };
            caller_role::Caller {
                env: &ctx.env,
                ports: &ports,
                grants: &pacer_hooks::NoopGrant,
            }
            .check(op, &params)?;
            let executor = ctx.env.get("PACER_ROLE").is_some_and(|v| v == "executor")
                || ports.executor_session();
            let mut local_ctx = ctx.clone();
            if executor {
                local_ctx.env.insert("PACER_ROLE".into(), "executor".into());
                if op == "canvas.check.run" {
                    return Err(CoreError::new(
                        Code::NotAllowed,
                        "PACER_ROLE=executor: running the design checks is for the pacer service; ask the person or the planner to run them, and read the findings with canvas_findings.",
                    ));
                }
            }
            let service_only = matches!(op, "canvas.check.run" | "canvas.board.screenshot");
            let inprocess = ctx.env.get("PACER_API").is_some_and(|v| v == "inprocess");
            if service_only && inprocess && !executor {
                return Err(CoreError::new(
                    Code::NotAllowed,
                    "This operation requires a running service",
                ));
            }
            // connectClient's no-service fallback still permits an ordinary
            // ready write (with no check plugins) against the local registry.
            let local_board_write = inprocess
                || !ctx.env.contains_key("PACER_PORT")
                    && std::fs::symlink_metadata(ctx.pacer_home.join("token"))
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if !executor
                && (service_only
                    || op == "canvas.board.set"
                        && !local_board_write
                        && matches!(params["status"].as_str(), Some("ready" | "approved")))
            {
                let token = native::service_route::service_token(ctx)?
                    .ok_or_else(|| unavailable("canvas service"))?;
                return scoped_call(ctx, &token, op, params).await.map_err(|e| {
                    if op == "canvas.board.screenshot" && e.code == Code::UnknownOp {
                        unavailable("canvas screenshot renderer")
                    } else {
                        e
                    }
                });
            }
            let registry = native::registry("");
            let entry = registry.get(op).ok_or_else(|| unavailable(op))?;
            (entry.call)(&local_ctx, params).await
        };
        tokio::select! {
            value = tokio::time::timeout(std::time::Duration::from_secs(timeout), run) =>
                value.map_err(|_| CoreError::new(Code::Unavailable, "Canvas request timed out"))?,
            _ = async {
                while !cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            } => Err(CoreError::new(Code::Unavailable, "Canvas request cancelled")),
        }
    }

    async fn invoke(
        &self,
        name: &str,
        mut params: Value,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, CoreError> {
        let mut ctx = self.ctx.at_now();
        if self.assistant {
            let Some((port, grant, turn)) = assistant_link(&ctx.env) else {
                return Err(CoreError::new(
                    Code::NotAllowed,
                    "This assistant MCP server has no live grant.",
                ));
            };
            ctx.env.insert("PACER_PORT".into(), port.to_string());
            return tokio::time::timeout(
                std::time::Duration::from_secs(15),
                scoped_call(
                    &ctx,
                    &grant,
                    "assistant.tool",
                    json!({"turnId":turn,"name":name,"params":params}),
                ),
            )
            .await
            .map_err(|_| unavailable("assistant service"))?;
        }
        // Credential priority matches the service caller policy. Never fall
        // through to owner operations when several identity variables are set.
        if ctx
            .env
            .get("PACER_ASSISTANT_GRANT")
            .is_some_and(|v| !v.is_empty())
        {
            return Err(unavailable("assistant grant surface"));
        }
        if name.starts_with("canvas_") {
            return self.canvas(&ctx, name, params, cancelled).await;
        }
        if name == "guard_feedback" {
            record_guard_feedback(&ctx, &params)?;
            return Ok(json!({"recorded": true}));
        }
        let run_grant = ctx.env.get("PACER_RUN_GRANT").filter(|v| !v.is_empty());
        let work_grant = ctx.env.get("PACER_WORK_GRANT").filter(|v| !v.is_empty());
        let op = if run_grant.is_some() {
            pacer_mcp::run_operation(name, &mut params)
        } else if name == "pacer_question" {
            pacer_mcp::question_operation(&mut params, false)
        } else {
            operation(name, work_grant.is_some())
        }
        .ok_or_else(|| unavailable(name))?;
        if let Some(id) = params.as_object_mut().and_then(|p| p.remove("task_id")) {
            params["id"] = id;
        }
        // All scoped calls use only the authenticated service door. Authorization
        // and native availability are service decisions, with no owner retry.
        if let Some(token) = run_grant.or(work_grant) {
            return scoped_call(&ctx, token, op, params).await;
        }
        let ports = caller_role::StoreCaller {
            ctx: &ctx,
            cwd: std::env::current_dir().unwrap_or_default(),
        };
        caller_role::Caller {
            env: &ctx.env,
            ports: &ports,
            grants: &pacer_hooks::NoopGrant,
        }
        .check(op, &params)?;
        if name == "delegate" {
            params["source"] = json!("planner");
        }
        // With a service running, its policy plugins and core-on rules apply (API-5, S1.15.9a). A
        // message speaks for the planner session; an executor session's identity cannot be sent.
        let executor =
            ctx.env.get("PACER_ROLE").is_some_and(|v| v == "executor") || ports.executor_session();
        let planner = (!executor)
            .then(|| native::msg_ops::planner_of(&ctx))
            .flatten();
        if let Some(reply) = native::service_route::through_service(
            &ctx,
            op,
            &params,
            &self.instance,
            planner.as_deref(),
        )
        .await
        {
            let value = reply?;
            return if name == "task_stop" {
                read_summary(&ctx, params["id"].as_str().unwrap_or_default())
            } else {
                Ok(value)
            };
        }
        if native::task_delegation_ops::is_delegation_op(op) {
            return match native::task_delegation_ops::admit(&ctx, op, &params)? {
                native::task_delegation_ops::Admission::Native(value) => Ok(value),
                native::task_delegation_ops::Admission::Core => Err(unavailable(op)),
            };
        }
        if name == "task_status" {
            let id = params["id"].as_str().unwrap_or_default();
            let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
            let task = store
                .read(id)
                .map_err(internal)?
                .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;
            return Ok(summarize(&task));
        }
        if name == "task_send" {
            let by = native::task_send_ops::caller_identity(
                &ctx,
                Some("mcp/stdio"),
                Some(&self.instance),
            );
            // The native send keeps the live-worker check and shared lease.
            let mut bridge = native::task_send_ops::NativeBridge { ctx: ctx.clone() };
            return native::task_send_ops::task_send(&ctx, params, by, &mut bridge).await;
        }
        if name == "task_stop" {
            let id = params["id"].as_str().unwrap_or_default().to_owned();
            native::task_stop_native(&ctx, params).await?;
            return read_summary(&ctx, &id);
        }
        if matches!(name, "task_wait" | "task_review") {
            let id = params["id"].as_str().unwrap_or_default().to_owned();
            let value = if name == "task_review" {
                native::diagnostic_recheck::task_review_then_recheck(&ctx, params, cancelled)
                    .await?
            } else {
                native::native_lifecycle_call(&ctx, op, params).await?
            };
            return if name == "task_wait" {
                read_summary(&ctx, &id)
            } else {
                Ok(value)
            };
        }
        if native::msg_writes::uses_bridge(op) {
            let mut bridge = pacer_message_turns::NativeBridge { ctx: ctx.clone() };
            return native::msg_writes::call(&ctx, op, params, &mut bridge).await;
        }
        if name == "dispatch_preview" {
            let mut bridge = native::preview_bridge::HttpBridge {
                ctx: ctx.clone(),
                status: self.status.clone(),
            };
            return native::preview_ops::dispatch_preview(&ctx, op, params, &mut bridge).await;
        }
        if name == "strategy_save" {
            let value = save_strategy(&ctx, &params)?;
            pacer_config_ops::config_writes::finish(&ctx, op, &value)?;
            return Ok(value);
        }
        let registry = native::service_registry("");
        let entry = registry.get(op).ok_or_else(|| unavailable(op))?;
        if native::needs_usage_broker(op) {
            let parts = native::status_runtime::broker_parts(
                &self.status,
                ctx.clone(),
                native::usage_broker_params(op, &params),
            );
            return match op {
                "routing.status" => {
                    native::status_ops::routing_status(&ctx, params, parts.await?).await
                }
                "routing.route" => native::status_ops::routing_route(&ctx, params, parts).await,
                // No `task.get` arm: an unscoped `task_status` is answered from the store summary
                // above, and a scoped session reaches `task.get` through `scoped_call` over the
                // service's HTTP door, which composes the broker parts itself.
                "strategy.preview" => {
                    pacer_config_ops::strategy_preview_ops::strategy_preview(&ctx, params, parts)
                        .await
                }
                _ => Err(unavailable(op)),
            };
        }
        let value = (entry.call)(&ctx, params).await?;
        pacer_config_ops::config_writes::finish(&ctx, op, &value)?;
        if name == "task_request_review" {
            let id = value["task"]["id"].as_str().unwrap_or_default();
            let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
            let task = store
                .read(id)
                .map_err(internal)?
                .ok_or_else(|| internal("reviewed task disappeared"))?;
            return Ok(json!({"task":summarize(&task)}));
        }
        if name == "strategy_list" {
            return Ok(json!({"strategies":value}));
        }
        if name == "report_limit" {
            let until = &value["exhaustedUntil"];
            return Ok(json!({"provider":value["provider"],"exhausted_until":until}));
        }
        Ok(value)
    }
}

/// `appendLabel`: one ground-truth label for the classifier benchmark. As in TypeScript it names a guard
/// event, no task, and nothing checks that the event exists.
fn record_guard_feedback(ctx: &Ctx, p: &Value) -> Result<(), CoreError> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let line = json!({"ts":ctx.now,"type":"guard_feedback","event_id":p["event_id"],"correct":p["correct"],"note":p["note"]});
    std::fs::create_dir_all(&ctx.pacer_home).map_err(internal)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(ctx.pacer_home.join("labels.jsonl"))
        .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()))
        .map_err(internal)
}

/// The whole wait of one `tools/list` for the service, its probe included.
const PLUGIN_LIST: std::time::Duration = std::time::Duration::from_secs(3);
/// Longer than the 60 s the service gives the plugin.
const PLUGIN_RUN: std::time::Duration = std::time::Duration::from_secs(75);

impl NativeBackend {
    async fn plugin_op(
        &self,
        op: &str,
        params: Value,
        limit: std::time::Duration,
    ) -> Result<Value, CoreError> {
        let ctx = self.ctx.at_now();
        let ports = caller_role::StoreCaller {
            ctx: &ctx,
            cwd: std::env::current_dir().unwrap_or_default(),
        };
        // The service sees a call on the owner token as the planner's, so an executor session with no
        // grant, an orchestrator and an assistant are refused here.
        if ctx.env.get("PACER_WORK_GRANT").is_none_or(String::is_empty)
            || ctx
                .env
                .get("PACER_ASSISTANT_GRANT")
                .is_some_and(|v| !v.is_empty())
        {
            caller_role::Caller {
                env: &ctx.env,
                ports: &ports,
                grants: &pacer_hooks::NoopGrant,
            }
            .check(op, &params)?;
        }
        native::service_route::plugin_call(&ctx, op, params, limit).await
    }
}

impl Backend for NativeBackend {
    fn plugin_tools(&self) -> pacer_mcp::PluginToolsFuture<'_> {
        Box::pin(async move {
            // No service, or a caller it refuses: the session has pacer's own tools only.
            let listed = self
                .plugin_op("plugin.tool.list", json!({}), PLUGIN_LIST)
                .await
                .unwrap_or_default();
            listed["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    from_value(json!({"name":t["name"],"description":t["description"],"inputSchema":t["inputSchema"]}))
                })
                .collect()
        })
    }

    fn call_plugin_tool(
        &self,
        plugin: &str,
        tool: &str,
        input: Value,
    ) -> pacer_mcp::PluginCallFuture<'_> {
        let input = serde_json::from_str::<Value>(&pacer_mcp::stringify_backend_json(&input)).ok();
        let params = json!({"plugin":plugin,"tool":tool,"input":input});
        Box::pin(async move {
            let answer = if input.is_some() {
                self.plugin_op("plugin.tool.call", params, PLUGIN_RUN).await
            } else {
                Err(CoreError::new(
                    Code::InvalidInput,
                    "native operations cannot represent lone UTF-16 surrogates or nonfinite numbers",
                ))
            };
            answer
                .map(from_value)
                .map_err(|error| pacer_mcp::PluginRefusal {
                    message: error.message,
                    hint: error.hint,
                })
        })
    }

    fn sanitize_output(&self, value: &mut Value) {
        redact_grants(value, &self.ctx.env);
    }

    fn call(&self, name: &str, arguments: Value) -> BackendFuture<'_> {
        self.call_cancellable(name, arguments, Arc::default())
    }

    fn call_cancellable(
        &self,
        name: &str,
        arguments: Value,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> BackendFuture<'_> {
        let name = name.to_owned();
        Box::pin(async move {
            // Native op Values contain Unicode scalars, not the MCP codec's private
            // sentinels. Reject values this API cannot represent before any effects.
            let arguments = serde_json::from_str(&pacer_mcp::stringify_backend_json(&arguments))
                .map_err(|_| "invalid_input: native operations cannot represent lone UTF-16 surrogates or nonfinite numbers".to_owned())?;
            self.invoke(&name, arguments, cancelled)
                .await
                .map(from_value)
                .map_err(|error| {
                    if self.assistant
                        || name.starts_with("canvas_")
                        || matches!(name.as_str(), "report_limit" | "guard_feedback")
                    {
                        return error.message;
                    }
                    // Keep the operation code visible in MCP's text error envelope.
                    let error = if error.code == Code::NotAllowed
                        && error.message.to_ascii_lowercase().contains("expired or revoked")
                        && error.hint.is_none()
                    {
                        error.hint("Refresh the grant through the issuing planner or service and reconnect.")
                    } else {
                        error
                    };
                    let message = pacer_mcp::stringify_json(&from_value(error.body()), None);
                    from_value(Value::String(message))
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
        })
    }
}

/// Exact environment credentials are removed even when an operation echoes them in
/// task data, error data, schema diagnostics or object keys. No broad text heuristic
/// may rewrite a publishing gate's ordinary refusal.
fn redact_grants(value: &mut Value, env: &HashMap<String, String>) {
    fn clean(text: &str, env: &HashMap<String, String>) -> String {
        let mut out = text.to_owned();
        for key in [
            "PACER_WORK_GRANT",
            "PACER_RUN_GRANT",
            "PACER_ASSISTANT_GRANT",
        ] {
            if let Some(token) = env.get(key).filter(|v| !v.is_empty()) {
                out = out.replace(token, "[redacted]");
            }
        }
        out
    }
    match value {
        Value::String(text) => *text = clean(text, env),
        Value::Array(values) => values.iter_mut().for_each(|v| redact_grants(v, env)),
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (key, mut value) in old {
                redact_grants(&mut value, env);
                map.insert(clean(&key, env), value);
            }
        }
        _ => {}
    }
}

async fn scoped_call(ctx: &Ctx, token: &str, op: &str, params: Value) -> Result<Value, CoreError> {
    native::service_route::service_call(ctx, token, op, params, &[]).await
}

fn read_summary(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let task = store
        .read(id)
        .map_err(internal)?
        .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;
    Ok(summarize(&task))
}

fn summarize(task: &Value) -> Value {
    let mut value = pacer_task_ops::task_reads::summarize_api_task(task);
    if task.get("difficultySource").is_some_and(|v| !v.is_null()) {
        for key in ["difficulty", "difficultySource", "model"] {
            if let Some(field) = task.get(key) {
                value[key] = field.clone();
            }
        }
    }
    if let Some(attempt) = value
        .get_mut("current_attempt")
        .and_then(Value::as_object_mut)
    {
        attempt.remove("phase");
        attempt.remove("harness_session");
    }
    value
}

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}
fn unavailable(tool: &str) -> CoreError {
    CoreError::new(
        Code::Unavailable,
        format!("{tool} is unavailable in this build"),
    )
}

/// Explicit table: similarly named tools do not imply authorization or an op.
fn operation(name: &str, grant: bool) -> Option<&'static str> {
    Some(match name {
        "budget_status" => "routing.status",
        "route" => "routing.route",
        "report_limit" => "limits.report",
        "dispatch_preview" => "dispatch.preview",
        "delegate" if grant => "dispatch.child",
        "delegate" => "task.delegate",
        "task_status" => "task.get",
        "task_wait" if grant => "dispatch.wait",
        "task_wait" => "task.wait",
        "task_stop" if grant => "dispatch.stop",
        "task_stop" => "task.stop",
        "task_send" => "task.send",
        "task_answer" => "task.answer",
        "task_review" if grant => "dispatch.review",
        "task_review" => "task.review",
        "task_request_review" => "task.request_review",
        "work_retry" => "dispatch.retry",
        "work_answer" => "dispatch.answer",
        "work_tree" => "dispatch.tree",
        "work_events" => "dispatch.events",
        "pacer_question" => "question.ask",
        "msg_send" => "msg.send",
        "msg_inbox" => "msg.inbox",
        "msg_wait" => "msg.wait",
        "msg_log" => "msg.log",
        "msg_read" => "msg.read",
        "msg_close" => "msg.close",
        "msg_policy" => "msg.policy",
        "tree_status" => "tree.status",
        "strategy_list" => "strategy.list",
        "strategy_show" => "strategy.show",
        "strategy_preview" => "strategy.preview",
        "strategy_save" => "strategy.save",
        "strategy_use" => "strategy.use",
        _ => return None,
    })
}

fn save_strategy(ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
    use pacer_config::strategy_write::{SaveOptions, save_strategy};
    let date = chrono::DateTime::from_timestamp_millis((ctx.now * 1000.0).trunc() as i64)
        .ok_or_else(|| internal("invalid time"))?;
    Ok(save_strategy(
        &ctx.pacer_home,
        p["name"].as_str().unwrap_or_default(),
        &p["draft"],
        p["reason"].as_str().unwrap_or_default(),
        SaveOptions {
            who: p["who"]
                .as_str()
                .or_else(|| ctx.env.get("PACER_AGENT").map(String::as_str))
                .unwrap_or("agent"),
            now_iso: &date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            overwrite: p["overwrite"] == true,
            active_ok: p["activeOk"] == true,
        },
    )?)
}

pub fn run_blocking(env: HashMap<String, String>, version: &str) -> i32 {
    run_mode_blocking(env, version, false)
}

/// The same native MCP transport with the assistant's one-turn catalog.
pub fn run_mode_blocking(env: HashMap<String, String>, version: &str, assistant: bool) -> i32 {
    // This door has no TypeScript child, independent of the CLI coexistence mode.
    pacer_foundation::core_off::set_off(true);
    let log_env = env.clone();
    let run = || -> Result<bool, Box<dyn std::error::Error>> {
        let mut ctx = Ctx::from_env();
        ctx.env = env;
        let nonempty = |key: &str| ctx.env.get(key).is_some_and(|v| !v.is_empty());
        let deferred = nonempty("PACER_ASSISTANT_GRANT");
        let mode = if assistant {
            if assistant_link(&ctx.env).is_some() {
                Mode::Assistant
            } else {
                Mode::AssistantUnavailable
            }
        } else if ctx
            .env
            .get("PACER_ROLE")
            .is_some_and(|v| v == "orchestrator")
            && !nonempty("PACER_RUN_GRANT")
        {
            Mode::RunGrantRequired
        } else if nonempty("PACER_RUN_GRANT") {
            Mode::RunGrant
        } else if nonempty("PACER_WORK_GRANT") {
            Mode::Grant
        } else {
            Mode::Planner
        };
        let mut backend = NativeBackend::new(ctx);
        backend.assistant = assistant;
        let mut server = McpServer::new(mode, version, backend)?;
        server.retain_tools(|name| {
            assistant
                || name == "run_grant_required"
                || (!deferred
                    && (mode == Mode::RunGrant
                        || name == "guard_feedback"
                        || (operation(name, mode == Mode::Grant).is_some()
                            || pacer_mcp::canvas::operation(name, &json!({})).is_some())))
        });
        let runtime = tokio::runtime::Runtime::new()?;
        // A recheck an accepted review started records its verdict first: up to 30 s after the
        // input ends, 5 s when told to stop (as the stdio door does).
        let stopped = runtime.block_on(async {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            let serve = pacer_mcp::run_stdio_cancel_on_eof(
                server,
                tokio::io::BufReader::new(tokio::io::stdin()),
                tokio::io::stdout(),
            );
            let stopped =
                tokio::select! { done = serve => { done?; false } _ = term.recv() => true };
            let limit = std::time::Duration::from_secs(if stopped { 5 } else { 30 });
            native::diagnostic_recheck::drain_pending(limit).await;
            Ok::<bool, std::io::Error>(stopped)
        })?;
        Ok(stopped)
    };
    match run() {
        Ok(stopped) => {
            if stopped {
                128 + 15
            } else {
                0
            }
        }
        Err(error) => {
            let mut message = Value::String(format!("pacer mcp: {error}"));
            redact_grants(&mut message, &log_env);
            eprintln!("{}", message.as_str().unwrap_or("pacer mcp failed"));
            1
        }
    }
}

/// A syntactically valid turn link grants only the service door. It never reads
/// a token file and never uses PACER_PORT as a fallback address.
fn assistant_link(env: &HashMap<String, String>) -> Option<(String, String, String)> {
    let grant = env.get("PACER_ASSISTANT_GRANT")?;
    let hash = grant.strip_prefix("pag_")?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let turn = env.get("PACER_ASSISTANT_TURN")?;
    if !(1..=128).contains(&turn.len())
        || !turn
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return None;
    }
    let base = env
        .get("PACER_ASSISTANT_URL")?
        .strip_prefix("http://127.0.0.1:")?;
    let port = base.strip_suffix('/').unwrap_or(base);
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((port.to_owned(), grant.clone(), turn.clone()))
}
