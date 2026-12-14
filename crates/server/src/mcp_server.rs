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
                let token = canvas_service_token(ctx)?;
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
        let run_grant = ctx.env.get("PACER_RUN_GRANT").filter(|v| !v.is_empty());
        let work_grant = ctx.env.get("PACER_WORK_GRANT").filter(|v| !v.is_empty());
        let op = if run_grant.is_some() {
            run_operation(name, &mut params)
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
            // S1's send bridge retains the live-worker check and shared lease.
            let mut bridge = native::task_send_sync::HttpBridge {
                target: None,
                ctx: ctx.clone(),
            };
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
                pacer_task_ops::task_review_native::task_review_core_off_cancellable(
                    &ctx, params, cancelled,
                )
                .await?
            } else {
                native::core_off_lifecycle_call(&ctx, op, params).await?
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
        let registry = native::registry("");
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
        Ok(value)
    }
}

impl Backend for NativeBackend {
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
                    if self.assistant || name.starts_with("canvas_") { return error.message; }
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

// A service-only canvas call may read an existing private owner token; it never
// creates one, repairs it, or retries a scoped refusal under that identity.
fn canvas_service_token(ctx: &Ctx) -> Result<String, CoreError> {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(ctx.pacer_home.join("token"))
        .map_err(|_| unavailable("canvas service"))?;
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file()
        || meta.mode() & 0o077 != 0
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.len() > 4096
    {
        return Err(unavailable("canvas service"));
    }
    let mut token = String::new();
    file.read_to_string(&mut token).map_err(internal)?;
    Ok(token.trim().to_owned())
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

/// Tool-to-operation adaptation only; the service owns the run-grant rules.
fn run_operation(name: &str, params: &mut Value) -> Option<&'static str> {
    Some(match name {
        "task_review" => "task.review",
        "task_stop" => "task.stop",
        "step_result" => "step.result",
        "step_artifact" => "step.artifact",
        "step_skip" => "step.skip",
        "step_retry" => "step.retry",
        "run_get" => "run.get",
        "run_sync_base" => "run.sync_base",
        "run_publish" => "run.publish",
        "run_decide" => "run.decide",
        "run_choose" => "run.choose",
        "run_submit_graph" => "run.submit_graph",
        "pacer_question" => {
            let action = params.as_object_mut()?.remove("action")?;
            let (op, keys): (&str, &[&str]) = match action.as_str()? {
                "ask" => (
                    "question.ask",
                    &[
                        "text",
                        "answerType",
                        "options",
                        "recommended",
                        "blocks",
                        "stepId",
                        "attempt",
                        "runId",
                        "artifact",
                    ],
                ),
                "answer" => ("question.answer", &["id", "answer", "note", "expect_rev"]),
                "escalate" => (
                    "question.escalate",
                    &["id", "suggested", "reason", "expect_rev"],
                ),
                "get" => ("question.get", &["id"]),
                "list" => ("question.list", &["run", "status"]),
                _ => return None,
            };
            params
                .as_object_mut()?
                .retain(|key, _| keys.contains(&key.as_str()));
            if op == "question.ask" && params.get("blocks").is_none() {
                params["blocks"] = json!("step");
            }
            op
        }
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

async fn scoped_call(ctx: &Ctx, token: &str, op: &str, params: Value) -> Result<Value, CoreError> {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use hyper_util::{
        client::legacy::{Client, connect::HttpConnector},
        rt::TokioExecutor,
    };
    // A numeric loopback port only; no caller-controlled host or URL.
    let port = ctx
        .env
        .get("PACER_PORT")
        .map_or(Ok(4317), |p| p.parse::<u16>())
        .map_err(|_| CoreError::new(Code::InvalidInput, "invalid PACER_PORT"))?;
    let request = Request::builder()
        .method("POST")
        .uri(format!("http://127.0.0.1:{port}/v3/ops/{op}"))
        .header("authorization", format!("Bearer {token}"))
        .header("origin", format!("http://127.0.0.1:{port}"))
        .header("x-pacer-client", "mcp/stdio")
        .header("content-type", "application/json")
        .body(Body::from(params.to_string()))
        .map_err(|_| unavailable("scoped service"))?;
    let client: Client<HttpConnector, Body> = Client::builder(TokioExecutor::new()).build_http();
    let response = client
        .request(request)
        .await
        .map_err(|_| unavailable("scoped service"))?;
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|_| unavailable("scoped service"))?
        .to_bytes();
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable("scoped service"))?;
    if let Some(error) = value.get("error") {
        return Err(native::config_sync::error(error));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| unavailable("scoped service"))
}

pub fn run_blocking(env: HashMap<String, String>, version: &str) -> i32 {
    run_mode_blocking(env, version, false)
}

/// The same native MCP transport with the assistant's one-turn catalog.
pub fn run_mode_blocking(env: HashMap<String, String>, version: &str, assistant: bool) -> i32 {
    // This door has no TypeScript child, independent of the CLI coexistence mode.
    pacer_foundation::core_off::set_off(true);
    let log_env = env.clone();
    let run = || -> Result<(), Box<dyn std::error::Error>> {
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
                        || (operation(name, mode == Mode::Grant).is_some()
                            || pacer_mcp::canvas::operation(name, &json!({})).is_some())))
        });
        let runtime = tokio::runtime::Runtime::new()?;
        runtime.block_on(pacer_mcp::run_stdio_cancel_on_eof(
            server,
            tokio::io::BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
        ))?;
        Ok(())
    };
    match run() {
        Ok(()) => 0,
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
