use crate::core_secrets::{self, CoreSecrets};
use crate::hello::{CoreBuild, NEEDS_HELLO, hello_body, hello_version};
use crate::stdio_events::{StdioEvents, snapshot as native_snapshot};
use crate::stdio_off;
use crate::stdio_plugins::{self, Done, Line, Ownership, PluginLink};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, Registry},
};
use pacer_plugin_ops::json as js_json;
use pacer_server_ops::native::{call_native, service_registry};
use serde_json::{Value, json};
use std::{collections::HashMap, io, process::Stdio, sync::Arc};

/// Caller-role check supplied by the HTTP service crate, which owns the grant store.
pub type DoorCheck = fn(&Ctx, &HashMap<String, String>, &str, &Value) -> Result<(), CoreError>;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command,
    signal::unix::{SignalKind, signal},
    sync::Mutex,
};

async fn write_line<W: AsyncWrite + Unpin>(out: &Mutex<W>, line: &[u8]) -> io::Result<()> {
    let mut out = out.lock().await;
    out.write_all(line).await?;
    out.flush().await
}

/// Request ids for ordinary native dispatch: null, strings and safe integers,
/// which the core's `JSON.parse`/`JSON.stringify` echo byte for byte. Every other
/// number forwards so the core's own echo decides, even one JavaScript happens to
/// round-trip, such as `1.5`.
fn natively_answered_id(id: &Value) -> bool {
    const MAX_SAFE: u64 = (1 << 53) - 1;
    match id {
        Value::Null | Value::String(_) => true,
        Value::Number(n) => n
            .as_i64()
            .map(i64::unsigned_abs)
            .or_else(|| n.as_u64())
            .is_some_and(|n| n <= MAX_SAFE),
        _ => false,
    }
}

/// The JSON-RPC error object. `rpc()` omits operation data; core-off answers keep `data.slice`
/// beside the code, and name the slice of the op they answer even when a bridge failed inside it.
fn error_rpc(id: &Value, error: CoreError) -> Value {
    let error = stdio_off::enrich(id, error);
    let mut rpc = error.rpc();
    if pacer_foundation::core_off::is_off()
        && let Some(slice) = error.data.as_ref().and_then(|d| d.get("slice"))
    {
        rpc["data"]["slice"] = slice.clone();
    }
    rpc
}

fn rpc_line(id: &Value, result: Result<Value, CoreError>) -> io::Result<Vec<u8>> {
    let response = match result {
        Ok(value) => json!({"jsonrpc":"2.0", "id":id, "result":value}),
        Err(error) => json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)}),
    };
    let mut bytes = serde_json::to_vec(&response)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Authorization refusals never forward to Core, including numeric ids whose
/// echo requires JavaScript binary64 rounding and negative-zero normalization.
fn refusal_line(id: &Value, error: CoreError) -> Vec<u8> {
    // The id already uses the quoted JavaScript representation. Import only
    // the ordinary response fields so lone-surrogate/string ids stay intact.
    let mut response =
        js_json::from_utf8(json!({"jsonrpc":"2.0", "id":null, "error":error_rpc(id, error)}));
    response["id"] = id.clone();
    let mut bytes = js_json::stringify(&response).into_bytes();
    bytes.push(b'\n');
    bytes
}

/// A finished native request; a task that panicked still answers its request.
async fn wait_done<O: AsyncWrite + Unpin>(
    out: &Mutex<O>,
    ids: &mut HashMap<tokio::task::Id, Value>,
    done: Result<(tokio::task::Id, Option<Vec<u8>>), tokio::task::JoinError>,
) -> io::Result<()> {
    let bytes = match done {
        Ok((task, bytes)) => {
            ids.remove(&task);
            bytes
        }
        Err(error) => ids
            .remove(&error.id())
            .map(|id| {
                let failed = CoreError::new(Code::Internal, "native request failed");
                rpc_line(&id, Err(failed))
            })
            .transpose()?,
    };
    if let Some(bytes) = bytes {
        write_line(out, &bytes).await?;
    }
    Ok(())
}

/// The plugin operations of one connection: their service, Core channel and running tasks.
struct Plugins {
    service: std::sync::Arc<pacer_server_ops::native::plugins::Service>,
    link: std::sync::Arc<PluginLink>,
    frames: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    tasks: tokio::task::JoinSet<Done>,
    ids: HashMap<tokio::task::Id, Value>,
}

/// Act on a finished plugin operation: answer the client or replay the line to Core.
async fn plugin_done<W: AsyncWrite + Unpin, O: AsyncWrite + Unpin>(
    core: &mut W,
    out: &Mutex<O>,
    done: Done,
) -> io::Result<()> {
    match done {
        Done::Reply(bytes) => write_line(out, &bytes).await,
        Done::Replay(line) => {
            core.write_all(&line).await?;
            core.flush().await
        }
        Done::Nothing => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn forward_input<
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send,
    O: AsyncWrite + Unpin,
>(
    mut input: R,
    mut core: W,
    out: &Mutex<O>,
    ctx: &Ctx,
    registry: &Registry<'_>,
    sync: (&str, &str, &mut tokio::sync::mpsc::UnboundedReceiver<Value>),
    core_build: &CoreBuild<'_>,
    plugins: &mut Plugins,
    events: &StdioEvents,
    scoped_work: bool,
    door: DoorCheck,
) -> io::Result<()> {
    // One native status runtime for the connection: usage reads and registry
    // entries go through the stdio door's plugin link, not the sealed TS route.
    let status = pacer_server_ops::native::status_runtime::stdio_runtime(plugins.link.clone());
    // The assistant's turn engine answers with this door's reads; there is no core target to read through here.
    pacer_assistant_ops::assistant_ops::engine::install(
        pacer_assistant_ops::assistant_ops::engine::Runtime::new(std::sync::Arc::new(
            pacer_server_ops::native::assistant_reads::ServeReads {
                core: None,
                status: status.clone(),
            },
        )),
    );
    let mut line = Vec::new();
    // Nothing is served until `hello` negotiates protocol 3; protocol 2 was removed (S8.2).
    let mut protocol = 0;
    // Native waits and agent effects run beside the input loop, as forwarded Core calls do.
    // IDs survive panics; EOF drains these tasks, and dropping the connection aborts them.
    let mut waits = tokio::task::JoinSet::<Option<Vec<u8>>>::new();
    let mut wait_ids = HashMap::new();
    loop {
        line.clear();
        // `read_until` is cancel safe: a partial line stays in `line` for the next call.
        let read = loop {
            tokio::select! {
                read = input.read_until(b'\n', &mut line) => break read?,
                Some(done) = waits.join_next_with_id(), if !waits.is_empty() => {
                    wait_done(out, &mut wait_ids, done).await?;
                }
                Some(frame) = plugins.frames.recv() => {
                    core.write_all(&frame).await?;
                    core.flush().await?;
                }
                Some(done) = plugins.tasks.join_next_with_id(), if !plugins.tasks.is_empty() => {
                    let done = stdio_plugins::finished(&mut plugins.ids, done);
                    plugin_done(&mut core, out, done).await?;
                }
            }
        };
        if read == 0 && line.is_empty() {
            // Plugin operations still need their Core channel until they finish.
            loop {
                tokio::select! {
                    Some(done) = waits.join_next_with_id(), if !waits.is_empty() => {
                        wait_done(out, &mut wait_ids, done).await?;
                    }
                    Some(frame) = plugins.frames.recv(), if !plugins.tasks.is_empty() => {
                        core.write_all(&frame).await?;
                        core.flush().await?;
                    }
                    Some(done) = plugins.tasks.join_next_with_id(), if !plugins.tasks.is_empty() => {
                        let done = stdio_plugins::finished(&mut plugins.ids, done);
                        plugin_done(&mut core, out, done).await?;
                    }
                    else => break,
                }
            }
            // As in TypeScript, EOF clears the event timer before requests drain.
            events.clear();
            return core.shutdown().await;
        }
        let request = serde_json::from_slice::<Value>(&line).ok();
        let method = request
            .as_ref()
            .and_then(|r| r.get("method"))
            .and_then(Value::as_str);
        let valid = request.as_ref().is_some_and(|r| {
            r["jsonrpc"] == "2.0"
                && r.get("id")
                    .is_none_or(|id| id.is_null() || id.is_string() || id.is_number())
        });
        if let (Some(id), Some(method)) = (request.as_ref().and_then(|r| r.get("id")), method) {
            stdio_off::remember(id, method);
        }
        let native_id = request
            .as_ref()
            .and_then(|r| r.get("id"))
            .is_none_or(natively_answered_id);
        if method == Some("hello")
            && valid
            && let Some(request) = request.as_ref()
        {
            if core_build.forward_hello || !native_id {
                if let Ok(version) = hello_version(request.get("params")) {
                    protocol = version;
                }
                core.write_all(&line).await?;
                core.flush().await?;
                continue;
            }
            match hello_version(request.get("params")) {
                Ok(version) => {
                    // The child still owns forwarded operations, so mirror only
                    // the accepted negotiation as a notification before the next line.
                    let notification = json!({"jsonrpc":"2.0", "method":"hello", "params":request.get("params").cloned().unwrap_or(Value::Null)});
                    let mut bytes = serde_json::to_vec(&notification)?;
                    bytes.push(b'\n');
                    core.write_all(&bytes).await?;
                    core.flush().await?;
                    protocol = version;
                    if let Some(id) = request.get("id") {
                        if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
                            eprintln!("native hello {id}");
                        }
                        let build = core_build.get().await;
                        let response =
                            json!({"jsonrpc":"2.0", "id":id, "result":hello_body(build)?});
                        let mut bytes = serde_json::to_vec(&response)?;
                        bytes.push(b'\n');
                        write_line(out, &bytes).await?;
                    }
                }
                Err(message) => {
                    if let Some(id) = request.get("id") {
                        let response = json!({"jsonrpc":"2.0", "id":id, "error":CoreError::new(Code::InvalidInput, message).rpc()});
                        let mut bytes = serde_json::to_vec(&response)?;
                        bytes.push(b'\n');
                        write_line(out, &bytes).await?;
                    }
                }
            }
            continue;
        }
        // Until a hello negotiates protocol 3 nothing is served: a client written for the
        // removed protocol 2 default gets a clear error instead of silently changed shapes.
        if protocol != 3
            && valid
            && method.is_some()
            && let Some(request) = request.as_ref()
        {
            if let Some(id) = request.get("id") {
                let error = CoreError::new(Code::InvalidInput, NEEDS_HELLO);
                write_line(out, &rpc_line(id, Err::<Value, _>(error))?).await?;
            }
            continue;
        }
        // Authorization must also see envelopes JSON.parse accepts but serde
        // rejects (for example a lone surrogate anywhere in params). Keep this
        // quoted representation local to the refusal gates; ordinary dispatch
        // and forwarding retain their existing parsing and id policy.
        let refusal_request = match request
            .as_ref()
            .map(|r| Ok(js_json::from_utf8(r.clone())))
            .unwrap_or_else(|| match js_json::parse(&line) {
                Ok(request) => Ok(request),
                Err(_) => js_json::parse_top_level(&line),
            }) {
            Ok(request) => Some(request),
            Err(js_json::TopLevelError::Invalid) => None,
            Err(js_json::TopLevelError::Indeterminate) => {
                if scoped_work && protocol == 3 {
                    let error =
                        CoreError::new(Code::NotAllowed, "cannot determine scoped request method");
                    write_line(out, &refusal_line(&Value::Null, error)).await?;
                    continue;
                }
                None
            }
        };
        let refusal_method = refusal_request
            .as_ref()
            .and_then(|r| r.get("method"))
            .and_then(Value::as_str);
        let refusal_valid = refusal_request.as_ref().is_some_and(|r| {
            r["jsonrpc"] == "2.0"
                && r.get("id").is_none_or(|id| {
                    id.is_null() || id.is_string() || js_json::number(id).is_some()
                })
        });
        // `client.*` is the person's own front door: a scoped session is refused, never forwarded.
        if scoped_work
            && protocol == 3
            && refusal_valid
            && let Some(request) = refusal_request.as_ref()
            && refusal_method.is_some_and(|name| {
                name.starts_with("client.") || name.starts_with("desktop.capture.")
            })
        {
            if let Some(id) = request.get("id") {
                let what = if refusal_method.is_some_and(|name| name.starts_with("client.")) {
                    "client operations are not available to a scoped session"
                } else {
                    "desktop capture is not available to a scoped session"
                };
                let error = CoreError::new(Code::NotAllowed, what);
                write_line(out, &refusal_line(id, error)).await?;
            }
            continue;
        }
        // Scoped host calls refuse natively before the all-scoped forwarding registry.
        if protocol == 3
            && refusal_valid
            && refusal_method
                .is_some_and(pacer_config_ops::host_check_clean_setup_ops::needs_host_effects)
            && let Err(error) =
                pacer_config_ops::host_check_clean_setup_ops::authorize_host_caller(&ctx.at_now())
        {
            if let Some(id) = refusal_request.as_ref().and_then(|r| r.get("id")) {
                write_line(out, &refusal_line(id, error)).await?;
            }
            continue;
        }
        // The caller-role table (R28b, FIX21), once, for every operation this door answers or
        // forwards. A scoped session with the core on is judged by the core.
        let judged = protocol == 3 && (pacer_foundation::core_off::is_off() || !scoped_work);
        if judged
            && valid
            && native_id
            && let Some(request) = request.as_ref()
            && let Some(name) = method
            && let Err(error) = door_verdict(
                door,
                ctx,
                name,
                request.get("params").cloned().unwrap_or(Value::Null),
            )
            .await
        {
            if let Some(id) = request.get("id") {
                write_line(out, &rpc_line(id, Err::<Value, _>(error))?).await?;
            }
            continue;
        }
        // Plugin ops decode with the JavaScript-compatible codec, which also
        // reads lines serde refuses (lone surrogates, nesting past 128).
        if let Some(plugin) =
            stdio_plugins::classify(&line, request.as_ref(), registry, natively_answered_id)
        {
            match plugin {
                // A line serde refused (lone surrogate, deep nesting) is judged all the same.
                Line::Answer { op, id, params }
                    if judged
                        && let Err(error) = door_verdict(door, ctx, op, params.clone()).await =>
                {
                    if let Some(id) = id {
                        write_line(out, &rpc_line(&id, Err::<Value, _>(error))?).await?;
                    }
                }
                Line::Answer { op, id, params } => stdio_plugins::spawn(
                    &mut plugins.tasks,
                    &mut plugins.ids,
                    &plugins.service,
                    &plugins.link,
                    ctx.at_now(),
                    (op, id, params),
                    line.clone(),
                ),
                Line::Forward => {
                    core.write_all(&line).await?;
                    core.flush().await?;
                }
            }
            continue;
        }
        if protocol == 3
            && valid
            && native_id
            && let Some(op) = method.and_then(|name| registry.get(name))
            && let Some(request) = request.as_ref()
        {
            let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
            if pacer_foundation::core_off::is_off()
                && pacer_server_ops::native::core_off_lifecycle(op.name)
            {
                pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                let result = pacer_server_ops::native::core_off_lifecycle_call(
                    &ctx.at_now(),
                    op.name,
                    params,
                )
                .await;
                if let Some(id) = request.get("id") {
                    write_line(out, &rpc_line(id, result)?).await?;
                }
                continue;
            }
            // The shared per-area forward decision: HTTP and stdio agree.
            if !pacer_server_ops::native::forward::stays_forwarded(&ctx.at_now(), op.name, &params)
            {
                let request_ctx = ctx.at_now();
                if pacer_server_ops::native::task_delegation_ops::is_delegation_op(op.name) {
                    use pacer_server_ops::native::task_delegation_ops::Admission;
                    let admitted = admit_blocking(&request_ctx, op.name, &params).await;
                    let result = match admitted {
                        Ok(Admission::Core) => {
                            if let Some(result) =
                                pacer_server_ops::native::doctor_fix::core_off_reply(
                                    &request_ctx,
                                    op.name,
                                    &params,
                                )
                                .await
                            {
                                pacer_server_ops::native::msg_write_sync::trace(
                                    op.name,
                                    request.get("id"),
                                );
                                if let Some(id) = request.get("id") {
                                    write_line(out, &rpc_line(id, result)?).await?;
                                }
                                continue;
                            }
                            core.write_all(&line).await?;
                            core.flush().await?;
                            continue;
                        }
                        Ok(Admission::Native(reply)) => Ok(reply),
                        Err(error) => Err(error),
                    };
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::client_ops::is_client_op(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    let result =
                        pacer_server_ops::native::client_ops::call(&request_ctx, op.name, params);
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::msg_writes::uses_bridge(op.name) {
                    use pacer_server_ops::native::{msg_write_sync, msg_writes};
                    msg_write_sync::trace(op.name, request.get("id"));
                    let id = request.get("id").cloned();
                    if op.name == "msg.wait" {
                        if let Some(result) = msg_writes::wait_now(&request_ctx, &params) {
                            if let Some(id) = id {
                                write_line(out, &rpc_line(&id, result)?).await?;
                            }
                            continue;
                        }
                        // A stdio caller is never the human, so a wait needs no Core publication.
                        let reply = id.clone();
                        let task = waits.spawn(async move {
                            let result = msg_writes::call(
                                &request_ctx,
                                "msg.wait",
                                params,
                                &mut msg_writes::NoBridge,
                            )
                            .await;
                            id.and_then(|id| rpc_line(&id, result).ok())
                        });
                        if let Some(id) = reply {
                            wait_ids.insert(task.id(), id);
                        }
                        continue;
                    }
                    let result = if pacer_foundation::core_off::is_off() {
                        // With the core off a message's turn starts in process (S5.6).
                        let mut bridge = pacer_message_turns::NativeBridge {
                            ctx: request_ctx.clone(),
                        };
                        msg_writes::call(&request_ctx, op.name, params, &mut bridge).await
                    } else {
                        let mut bridge = msg_write_sync::StdioBridge {
                            ctx: request_ctx.clone(),
                            core: &mut core,
                            prefix: sync.0,
                            key: sync.1,
                            replies: &mut *sync.2,
                        };
                        msg_writes::call(&request_ctx, op.name, params, &mut bridge).await
                    };
                    if matches!(&result, Err(error) if error.message == msg_writes::FORWARD_DUPLICATE_ANSWER)
                    {
                        core.write_all(&line).await?;
                        core.flush().await?;
                        continue;
                    }
                    if let Some(id) = id {
                        write_line(out, &rpc_line(&id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::session_lifecycle_ops::uses_admission(op.name) {
                    use pacer_server_ops::native::session_lifecycle_ops::{
                        Admission, AdmitExtras, admit_with,
                    };
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    // An admitted request is forwarded unchanged: the Core child answers
                    // forwarded requests concurrently, and a session start can take minutes.
                    let hand_back_by = (op.name == "task.hand_back").then(|| {
                        pacer_server_ops::native::task_send_ops::caller_identity(
                            &request_ctx,
                            request.get("client").and_then(Value::as_str),
                            request.get("clientInstance").and_then(Value::as_str),
                        )
                    });
                    let extras = AdmitExtras { hand_back_by };
                    let result = match admit_with(&request_ctx, op.name, &params, &extras) {
                        Ok(Admission::Core) => {
                            core.write_all(&line).await?;
                            core.flush().await?;
                            continue;
                        }
                        Ok(Admission::Native(reply)) => Ok(reply),
                        Err(error) => Err(error),
                    };
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::assistant_turn_sync::needs_bridge(op.name)
                    && !pacer_assistant_ops::assistant_ops::turn::bridges(
                        &request_ctx,
                        op.name,
                        &params,
                    )
                {
                    use pacer_assistant_ops::assistant_ops::turn;
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    let id = request.get("id").cloned();
                    if op.name == "assistant.summarise" {
                        // A summary can take minutes: it runs beside the loop, so a cancel still gets through.
                        let reply = id.clone();
                        let task = waits.spawn(async move {
                            let result = turn::assistant_summarise(&request_ctx, params).await;
                            id.and_then(|id| rpc_line(&id, result).ok())
                        });
                        if let Some(id) = reply {
                            wait_ids.insert(task.id(), id);
                        }
                        continue;
                    }
                    let result = if op.name == "assistant.ask" {
                        turn::assistant_ask(&request_ctx, params).await
                    } else {
                        turn::assistant_cancel(&request_ctx, params).await
                    };
                    if let Some(id) = id {
                        write_line(out, &rpc_line(&id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::assistant_turn_sync::needs_bridge(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    if op.name == "assistant.summarise" {
                        // A valid one is forwarded unchanged: the Core child answers forwarded requests
                        // concurrently, so a summary does not hold up this connection.
                        match pacer_server_ops::native::assistant_turn_sync::check(
                            &request_ctx,
                            op.name,
                            params,
                        )
                        .map(|()| {
                            pacer_server_ops::native::assistant_turn_sync::busy_reply(
                                &request_ctx,
                                op.name,
                            )
                        }) {
                            Ok(Some(reply)) => {
                                if let Some(id) = request.get("id") {
                                    write_line(out, &rpc_line(id, reply)?).await?;
                                }
                            }
                            Ok(None) => {
                                core.write_all(&line).await?;
                                core.flush().await?;
                            }
                            Err(error) => {
                                if let Some(id) = request.get("id") {
                                    write_line(out, &rpc_line(id, Err(error))?).await?;
                                }
                            }
                        }
                        continue;
                    }
                    let mut bridge = pacer_server_ops::native::assistant_turn_sync::StdioBridge {
                        core: &mut core,
                        prefix: sync.0,
                        key: sync.1,
                        replies: &mut *sync.2,
                    };
                    let result = pacer_server_ops::native::assistant_turn_sync::call(
                        &request_ctx,
                        op.name,
                        params,
                        &mut bridge,
                    )
                    .await;
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::task_send_ops::needs_task_send_bridge(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    let by = pacer_server_ops::native::task_send_ops::caller_identity(
                        &request_ctx,
                        None,
                        None,
                    );
                    let result = if pacer_foundation::core_off::is_off() {
                        let mut bridge = pacer_server_ops::native::task_send_ops::NativeBridge {
                            ctx: request_ctx.clone(),
                        };
                        pacer_server_ops::native::task_send_ops::task_send(
                            &request_ctx,
                            params,
                            by,
                            &mut bridge,
                        )
                        .await
                    } else {
                        let mut bridge = pacer_server_ops::native::task_send_sync::StdioBridge {
                            core: &mut core,
                            prefix: sync.0,
                            key: sync.1,
                            replies: &mut *sync.2,
                        };
                        pacer_server_ops::native::task_send_ops::task_send(
                            &request_ctx,
                            params,
                            by,
                            &mut bridge,
                        )
                        .await
                    };
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::preview_ops::needs_dispatch_parts(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    let mut bridge = pacer_server_ops::native::preview_bridge::StdioBridge {
                        core: &mut core,
                        frames: &mut plugins.frames,
                        ctx: request_ctx.clone(),
                        status: std::sync::Arc::clone(&status),
                    };
                    let result = pacer_server_ops::native::preview_ops::dispatch_preview(
                        &request_ctx,
                        op.name,
                        params,
                        &mut bridge,
                    )
                    .await;
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::enforcement_ops::needs_dispatch_parts(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    if pacer_foundation::core_off::is_off() {
                        let result = match op.name {
                            "dispatch.enforcement" => {
                                pacer_server_ops::native::enforcement_ops::dispatch_enforcement_native(
                                    &request_ctx,
                                    params,
                                )
                                .await
                            }
                            _ => {
                                pacer_server_ops::native::enforcement_ops::dispatch_enforcement_denied_native(
                                    &request_ctx,
                                    params,
                                )
                                .await
                            }
                        };
                        if let Some(id) = request.get("id") {
                            write_line(out, &rpc_line(id, result)?).await?;
                        }
                        continue;
                    }
                    let mut bridge =
                        pacer_server_ops::native::dispatch_enforcement_sync::StdioBridge {
                            core: &mut core,
                            prefix: sync.0,
                            key: sync.1,
                            replies: &mut *sync.2,
                        };
                    let result = match op.name {
                        "dispatch.enforcement" => {
                            pacer_server_ops::native::enforcement_ops::dispatch_enforcement(
                                &request_ctx,
                                params,
                                &mut bridge,
                            )
                            .await
                        }
                        _ => {
                            pacer_server_ops::native::enforcement_ops::dispatch_enforcement_denied(
                                &request_ctx,
                                params,
                                &mut bridge,
                            )
                            .await
                        }
                    };
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_config_ops::setup_effects::uses_effects(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    let mut effects = pacer_server_ops::native::setup_effects_sync::StdioEffects {
                        core: &mut core,
                        prefix: sync.0,
                        key: sync.1,
                        replies: &mut *sync.2,
                    };
                    // With a core its plugin frames need this loop to pump them, so the core
                    // renders the status; with none, the door's built-in readers answer.
                    let mut planner = pacer_server_ops::native::planner_effects::PlannerEffects {
                        inner: &mut effects,
                        ctx: request_ctx.clone(),
                        status: pacer_foundation::core_off::is_off()
                            .then(|| std::sync::Arc::clone(&status)),
                    };
                    let result = pacer_config_ops::setup_effects::call(
                        &request_ctx,
                        op.name,
                        params,
                        false,
                        &mut planner,
                    )
                    .await;
                    if let Some(id) = request.get("id") {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                if pacer_server_ops::native::install_apply_sync::uses_effects(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    match pacer_server_ops::native::install_apply_sync::admit(
                        &request_ctx,
                        op.name,
                        &params,
                    ) {
                        Ok(()) if pacer_foundation::core_off::is_off() => {
                            let result =
                                pacer_server_ops::native::install_apply_sync::call_core_off(
                                    &request_ctx,
                                    op.name,
                                    params,
                                )
                                .await;
                            if let (Some(id), Some(result)) = (request.get("id"), result) {
                                write_line(out, &rpc_line(id, result)?).await?;
                            }
                        }
                        Ok(()) => {
                            core.write_all(&line).await?;
                            core.flush().await?;
                        }
                        Err(error) => {
                            if let Some(id) = request.get("id") {
                                write_line(out, &rpc_line(id, Err(error))?).await?;
                            }
                        }
                    }
                    continue;
                }
                if pacer_server_ops::native::agent_apply_sync::uses_effects(op.name) {
                    pacer_server_ops::native::msg_write_sync::trace(op.name, request.get("id"));
                    match pacer_server_ops::native::agent_apply_sync::admit(
                        &request_ctx,
                        op.name,
                        &params,
                    ) {
                        Ok(()) => {
                            if let Some(mut effects) =
                                pacer_server_ops::native::agent_apply_sync::native_effects(
                                    &request_ctx,
                                    &params,
                                )
                            {
                                let id = request.get("id").cloned();
                                let reply = id.clone();
                                let name = op.name.to_owned();
                                let task = waits.spawn(async move {
                                    let result = pacer_server_ops::native::agent_apply_sync::call(
                                        &request_ctx,
                                        &name,
                                        params,
                                        &mut effects,
                                    )
                                    .await;
                                    id.and_then(|id| rpc_line(&id, result).ok())
                                });
                                if let Some(id) = reply {
                                    wait_ids.insert(task.id(), id);
                                }
                            } else {
                                core.write_all(&line).await?;
                                core.flush().await?;
                            }
                        }
                        Err(error) => {
                            if let Some(id) = request.get("id") {
                                write_line(out, &rpc_line(id, Err(error))?).await?;
                            }
                        }
                    }
                    continue;
                }
                if op.name == "task.wait" {
                    let task_id = params
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if task_id.is_empty() {
                        if let Some(id) = request.get("id") {
                            let error = CoreError::new(
                                Code::InvalidInput,
                                "id: Invalid input: expected string, received undefined",
                            );
                            let response =
                                json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)});
                            let mut bytes = serde_json::to_vec(&response)?;
                            bytes.push(b'\n');
                            write_line(out, &bytes).await?;
                        }
                        continue;
                    }
                    match pacer_server_ops::native::task_wait_sync::stdio_probe(
                        &mut core, sync.0, sync.1, &task_id, sync.2,
                    )
                    .await
                    {
                        Ok(probe)
                            if pacer_server_ops::native::task_wait_sync::task_wait_stays_forwarded(&probe) =>
                        {
                            core.write_all(&line).await?;
                            core.flush().await?;
                            continue;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            if let Some(id) = request.get("id") {
                                let response =
                                    json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)});
                                let mut bytes = serde_json::to_vec(&response)?;
                                bytes.push(b'\n');
                                write_line(out, &bytes).await?;
                            }
                            continue;
                        }
                    }
                }
                if op.name == "task.review" {
                    let task_id = params
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if task_id.is_empty() {
                        if let Some(id) = request.get("id") {
                            let error = CoreError::new(
                                Code::InvalidInput,
                                "id: Invalid input: expected string, received undefined",
                            );
                            let response =
                                json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)});
                            let mut bytes = serde_json::to_vec(&response)?;
                            bytes.push(b'\n');
                            write_line(out, &bytes).await?;
                        }
                        continue;
                    }
                    match pacer_server_ops::native::task_review_sync::stdio_probe(
                        &mut core, sync.0, sync.1, &params, sync.2,
                    )
                    .await
                    {
                        Ok(probe)
                            if pacer_server_ops::native::task_review_sync::task_review_stays_forwarded(
                                &probe,
                            ) =>
                        {
                            core.write_all(&line).await?;
                            core.flush().await?;
                            continue;
                        }
                        Ok(probe) => {
                            let verdict = params
                                .get("verdict")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let kind = params
                                .get("kind")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let note = params
                                .get("note")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let task_id = task_id.clone();
                            let result = call_native(
                                &request_ctx,
                                op,
                                params,
                                request.get("id"),
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                Some(probe),
                                Some(Box::pin(pacer_server_ops::native::task_review_sync::stdio_effects(
                                    &mut core,
                                    sync.0,
                                    sync.1,
                                    &task_id,
                                    &verdict,
                                    kind.as_deref(),
                                    note.as_deref(),
                                    sync.2,
                                ))
                                    as pacer_foundation::api::OpFuture<'_>),
                            )
                            .await;
                            if let Some(id) = request.get("id") {
                                let response = match result {
                                    Ok(value) => {
                                        json!({"jsonrpc":"2.0", "id":id, "result":value})
                                    }
                                    Err(error) => {
                                        json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)})
                                    }
                                };
                                let mut bytes = serde_json::to_vec(&response)?;
                                bytes.push(b'\n');
                                write_line(out, &bytes).await?;
                            }
                            continue;
                        }
                        Err(error) => {
                            if let Some(id) = request.get("id") {
                                let response =
                                    json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)});
                                let mut bytes = serde_json::to_vec(&response)?;
                                bytes.push(b'\n');
                                write_line(out, &bytes).await?;
                            }
                            continue;
                        }
                    }
                }
                if op.name == "task.stop" {
                    let task_id = params
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if task_id.is_empty() {
                        if let Some(id) = request.get("id") {
                            let error = CoreError::new(
                                Code::InvalidInput,
                                "id: Invalid input: expected string, received undefined",
                            );
                            let response =
                                json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)});
                            let mut bytes = serde_json::to_vec(&response)?;
                            bytes.push(b'\n');
                            write_line(out, &bytes).await?;
                        }
                        continue;
                    }
                    match pacer_server_ops::native::task_stop_sync::stdio_probe(
                        &mut core, sync.0, sync.1, &task_id, sync.2,
                    )
                    .await
                    {
                        Ok(probe)
                            if pacer_server_ops::native::task_stop_sync::task_stop_stays_forwarded(&probe) =>
                        {
                            core.write_all(&line).await?;
                            core.flush().await?;
                            continue;
                        }
                        Ok(probe) => {
                            let before = probe
                                .get("beforeState")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let task_id = task_id.clone();
                            let result = call_native(
                                &request_ctx,
                                op,
                                params,
                                request.get("id"),
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                Some(probe),
                                Some(Box::pin(pacer_server_ops::native::task_stop_sync::stdio_effects(
                                    &mut core,
                                    sync.0,
                                    sync.1,
                                    &task_id,
                                    before.as_deref(),
                                    sync.2,
                                ))
                                    as pacer_foundation::api::OpFuture<'_>),
                                None,
                                None,
                            )
                            .await;
                            if let Some(id) = request.get("id") {
                                let response = match result {
                                    Ok(value) => {
                                        json!({"jsonrpc":"2.0", "id":id, "result":value})
                                    }
                                    Err(error) => {
                                        json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)})
                                    }
                                };
                                let mut bytes = serde_json::to_vec(&response)?;
                                bytes.push(b'\n');
                                write_line(out, &bytes).await?;
                            }
                            continue;
                        }
                        Err(error) => {
                            if let Some(id) = request.get("id") {
                                let response =
                                    json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)});
                                let mut bytes = serde_json::to_vec(&response)?;
                                bytes.push(b'\n');
                                write_line(out, &bytes).await?;
                            }
                            continue;
                        }
                    }
                }
                let add_params = (op.name == "account.add").then(|| params.clone());
                let mut result = if pacer_server_ops::native::needs_usage_broker(op.name) {
                    let broker_params =
                        pacer_server_ops::native::usage_broker_params(op.name, &params);
                    let status_op = call_native(
                        &request_ctx,
                        op,
                        params,
                        request.get("id"),
                        None,
                        Some(
                            Box::pin(pacer_server_ops::native::status_runtime::broker_parts(
                                &status,
                                request_ctx.clone(),
                                broker_params,
                            )) as pacer_foundation::api::OpFuture<'_>,
                        ),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                    pacer_server_ops::native::status_runtime::pump_frames(
                        status_op,
                        &mut plugins.frames,
                        &mut core,
                    )
                    .await
                    .unwrap_or_else(pump_failed)
                } else if pacer_server_ops::native::needs_snapshot_bridge(op.name) {
                    // Send the probe first so the reply future no longer borrows
                    // `core`: the native status computation makes plugin calls,
                    // and the loop must keep pumping core frames while it waits.
                    let sent = pacer_server_ops::native::snapshot_sync::stdio_send(
                        &mut core, sync.0, sync.1,
                    )
                    .await;
                    let snapshot_op = match sent {
                        Ok(id) => Box::pin(call_native(
                            &request_ctx,
                            op,
                            params,
                            request.get("id"),
                            None,
                            None,
                            None,
                            None,
                            Some(
                                pacer_server_ops::native::status_runtime::with_native_status(
                                    &status,
                                    request_ctx.clone(),
                                    Box::pin(pacer_server_ops::native::snapshot_sync::stdio_reply(
                                        sync.2, id,
                                    ))
                                        as pacer_foundation::api::OpFuture<'_>,
                                )
                                    as pacer_foundation::api::OpFuture<'_>,
                            ),
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                        )) as pacer_foundation::api::OpFuture<'_>,
                        Err(error) => Box::pin(async move { Err(error) })
                            as pacer_foundation::api::OpFuture<'_>,
                    };
                    pacer_server_ops::native::status_runtime::pump_frames(
                        snapshot_op,
                        &mut plugins.frames,
                        &mut core,
                    )
                    .await
                    .unwrap_or_else(pump_failed)
                } else if pacer_server_ops::native::needs_session_probe(op.name) {
                    call_native(
                        &request_ctx,
                        op,
                        params,
                        request.get("id"),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .await
                } else if op.name == "account.list" {
                    // The parts are computed natively; the status computation makes plugin
                    // calls, so keep pumping core frames while it waits.
                    let list_op = call_native(
                        &request_ctx,
                        op,
                        params,
                        request.get("id"),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(Box::pin(
                            pacer_server_ops::native::status_runtime::account_list_parts(
                                &status,
                                request_ctx.clone(),
                            ),
                        )
                            as pacer_foundation::api::OpFuture<'_>),
                        None,
                        None,
                        None,
                        None,
                    );
                    pacer_server_ops::native::status_runtime::pump_frames(
                        list_op,
                        &mut plugins.frames,
                        &mut core,
                    )
                    .await
                    .unwrap_or_else(pump_failed)
                } else if pacer_server_ops::native::needs_core_bridge(op.name) {
                    match pacer_server_ops::native::p8_bridge_ops::bridge_params(op.name, &params) {
                        Ok(bridge_params) => {
                            let op_name = op.name.to_owned();
                            call_native(
                                &request_ctx,
                                op,
                                params,
                                request.get("id"),
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                Some(Box::pin(pacer_server_ops::native::core_bridge_sync::stdio(
                                    &mut core,
                                    sync.0,
                                    sync.1,
                                    &op_name,
                                    bridge_params,
                                    sync.2,
                                ))
                                    as pacer_foundation::api::OpFuture<'_>),
                                None,
                                None,
                                None,
                                None,
                            )
                            .await
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    call_native(
                        &request_ctx,
                        op,
                        params,
                        request.get("id"),
                        Some(Box::pin(pacer_server_ops::native::config_sync::stdio(
                            &mut core, sync.0, sync.1, op.name, sync.2,
                        ))
                            as pacer_foundation::api::OpFuture<'_>),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .await
                };
                // A Claude or Codex add replies with its list row. The row is read in a second
                // step, after the add and its endpoint sync, so that the status computation can
                // pump core frames while it waits (the sync future held `core` until now).
                if let (Some(params), Ok(reply)) = (add_params.as_ref(), result.as_mut())
                    && pacer_account_ops::account_add_needs_row(params)
                {
                    let row = pacer_account_ops::account_add_row(
                        &request_ctx,
                        reply.take(),
                        Box::pin(
                            pacer_server_ops::native::status_runtime::account_list_parts(
                                &status,
                                request_ctx.clone(),
                            ),
                        ),
                    );
                    match pacer_server_ops::native::status_runtime::pump_frames(
                        row,
                        &mut plugins.frames,
                        &mut core,
                    )
                    .await
                    .unwrap_or_else(pump_failed)
                    {
                        Ok(done) => *reply = done,
                        Err(error) => result = Err(error),
                    }
                }
                if let Some(id) = request.get("id") {
                    let response = match result {
                        Ok(value) => json!({"jsonrpc":"2.0", "id":id, "result":value}),
                        Err(error) => {
                            json!({"jsonrpc":"2.0", "id":id, "error":error_rpc(id, error)})
                        }
                    };
                    let mut bytes = serde_json::to_vec(&response)?;
                    bytes.push(b'\n');
                    write_line(out, &bytes).await?;
                }
                continue;
            }
        }
        // `snapshot` and `subscribe` are not operations, so they never reach the
        // registry. Answer them in the front door instead of mirroring them to
        // Core (which would make it emit a second stream of event notifications).
        if !scoped_work
            && valid
            && native_id
            && let Some(request) = request.as_ref()
            && let Some(method) = method
        {
            let id = request.get("id");
            match method {
                "snapshot" => {
                    let result =
                        native_snapshot(&mut core, &ctx.at_now(), (sync.0, sync.1, &mut *sync.2))
                            .await;
                    if let Some(id) = id {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                "subscribe" => {
                    let result = events.subscribe(ctx, request.get("params"));
                    if let Some(id) = id {
                        write_line(out, &rpc_line(id, result)?).await?;
                    }
                    continue;
                }
                _ => {}
            }
        }
        core.write_all(&line).await?;
        core.flush().await?;
    }
}

async fn forward_output<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    mut core: R,
    out: &Mutex<W>,
    sync_id: &str,
    sync: tokio::sync::mpsc::UnboundedSender<Value>,
    plugins: &PluginLink,
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if core.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        // Before serde: plugin envelopes may hold lone surrogates or deep nesting.
        if plugins.route(&line) {
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&line)
            && value
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with(&format!("{sync_id}:")))
        {
            let _ = sync.send(value);
            continue;
        }
        write_line(out, &line).await?;
    }
}

/// Build the runtime only when the CLI selects the stdio transport.
pub fn run_stdio_blocking(
    core: Option<Vec<String>>,
    env: HashMap<String, String>,
    door: DoorCheck,
) -> i32 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => {
            let code = runtime.block_on(run_stdio(core, env, door));
            // A blocking stdin read can remain pending after an early core exit.
            runtime.shutdown_background();
            code
        }
        Err(error) => {
            eprintln!("pacer: could not start runtime: {error}");
            1
        }
    }
}

/// One core child per connection; forwarded lines retain their original bytes.
pub async fn run_stdio(
    core: Option<Vec<String>>,
    env: HashMap<String, String>,
    door: DoorCheck,
) -> i32 {
    let result = proxy(core, env, door).await;
    // Turns still running end with the connection, stored as interrupted.
    pacer_assistant_ops::assistant_ops::engine::shutdown(std::time::Duration::from_secs(3)).await;
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pacer: stdio proxy: {error}");
            1
        }
    }
}

async fn proxy(
    core: Option<Vec<String>>,
    env: HashMap<String, String>,
    door: DoorCheck,
) -> io::Result<i32> {
    // A scoped session is authorized by the core alone, so nothing runs natively: a work grant,
    // an enforcement or assistant identity (API-5), or an orchestrator turn with or without its
    // run grant (API-5b).
    let scoped_work = env.contains_key("PACER_WORK_GRANT")
        || env.contains_key("PACER_RUN_GRANT")
        || env
            .get("PACER_ROLE")
            .is_some_and(|role| role == "orchestrator")
        // As in TypeScript, an empty identity is no identity.
        || ["PACER_ENFORCEMENT_TOKEN", "PACER_ASSISTANT_GRANT"]
            .iter()
            .any(|name| env.get(*name).is_some_and(|value| !value.is_empty()));
    let core_off = core.is_none();
    pacer_foundation::core_off::set_off(core_off);
    let forward = env
        .get("PACER_FORWARD_OPS")
        .map(String::as_str)
        .unwrap_or("");
    let forward = if core_off {
        if !forward.is_empty() {
            eprintln!("pacer: PACER_FORWARD_OPS is ignored when PACER_CORE=off");
        }
        ""
    } else {
        forward
    };
    if !forward.is_empty() {
        eprintln!("pacer: PACER_FORWARD_OPS={forward}");
    }
    let scoped_list = scoped_work.then(|| pacer_server_ops::native::scoped_forward(core_off));
    let registry = service_registry(scoped_list.as_deref().unwrap_or(forward));
    // With no core the door answers hello itself, scoped or not: nothing can take a forward.
    let forward_hello = (scoped_work
        && !core_off
        && !env
            .get("PACER_WORK_GRANT")
            .is_some_and(|grant| !grant.is_empty()))
        || forward
            .split(',')
            .map(str::trim)
            .any(|name| name == "*" || name == "hello");
    let (program, prefix): (&str, &[String]) = match &core {
        Some(argv) => argv
            .split_first()
            .map(|(program, prefix)| (program.as_str(), prefix))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty core argv"))?,
        None => ("", &[]),
    };
    let sync_id = hex::encode(rand::random::<[u8; 32]>());
    let sync_key = hex::encode(rand::random::<[u8; 32]>());
    let (sync_tx, mut sync_rx) = tokio::sync::mpsc::unbounded_channel();
    let core_build = CoreBuild {
        enabled: !core_off,
        forward_hello,
        program,
        prefix,
        env: &env,
        value: tokio::sync::OnceCell::new(),
    };
    let mut ctx = Ctx::from_env();
    // The caller-role table judges the environment this connection was given.
    ctx.env = env.clone();
    // Only the HTTP front door may assert how a message caller authenticated.
    ctx.env
        .remove(pacer_server_ops::native::msg_ops::CALLER_AUTH_ENV);
    ctx.env.remove(core_secrets::ANNOUNCE_ENV);
    // The core child's env fixes who owns plugin processes for this connection.
    let (ownership, host_socket) = Ownership::start(&env, &ctx.pacer_home, scoped_work).await?;
    crate::core_process::record_stdio(&env, &host_socket);
    let (link, frames) = PluginLink::new(&sync_id, &sync_key);
    if let Some((reports, requests)) = ownership.crash_reports().zip(ownership.door_requests()) {
        let ipc: std::sync::Arc<dyn pacer_plugin_ops::ipc::CoreIpc> = link.clone();
        let core = move || {
            let ipc = ipc.clone();
            async move { Some((ipc, String::new())) }
        };
        tokio::spawn(pacer_server_ops::native::plugins::deliver_crashes(
            reports,
            core.clone(),
        ));
        tokio::spawn(pacer_server_ops::native::plugins::deliver_door_requests(
            requests, core,
        ));
    }
    let mut plugins = Plugins {
        service: std::sync::Arc::clone(&ownership.service),
        link,
        frames,
        tasks: tokio::task::JoinSet::new(),
        ids: HashMap::new(),
    };
    let secrets = CoreSecrets {
        internal_token: None,
        owner_key: host_socket.owner_key(),
        native_config_sync_key: Some(sync_key.clone()),
    };
    // One stdout lock serializes request replies, forwarded lines and notifications.
    let out = Arc::new(Mutex::new(tokio::io::stdout()));
    let events = StdioEvents::start(Arc::clone(&out), ctx.clone());
    let session = async {
        if core_off {
            // No child: the door writes to a sink that answers `unavailable`.
            let (lines, replies) = tokio::sync::mpsc::unbounded_channel();
            let pump =
                stdio_off::spawn_replies(replies, Arc::clone(&out), sync_id.clone(), sync_tx);
            let incoming = forward_input(
                BufReader::new(tokio::io::stdin()),
                stdio_off::OffCore::new(lines),
                &out,
                &ctx,
                &registry,
                (&sync_id, &sync_key, &mut sync_rx),
                &core_build,
                &mut plugins,
                &events,
                scoped_work,
                door,
            )
            .await;
            // The sink is dropped with `forward_input`; let the pump flush what is queued.
            let _ = pump.await;
            return incoming.map(|()| 0);
        }
        let mut command = Command::new(program);
        host_socket
            .apply(command.args(prefix).args(["api", "--stdio"]).envs(&env))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = core_secrets::announce(&mut command).spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing core stdin"))?;
        // Before any forwarded line: Core reads the frame first.
        core_secrets::send(&mut input, &secrets).await?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing core stdout"))?;
        let link = std::sync::Arc::clone(&plugins.link);
        let incoming = forward_input(
            BufReader::new(tokio::io::stdin()),
            input,
            &out,
            &ctx,
            &registry,
            (&sync_id, &sync_key, &mut sync_rx),
            &core_build,
            &mut plugins,
            &events,
            scoped_work,
            door,
        );
        let outgoing = forward_output(BufReader::new(output), &out, &sync_id, sync_tx, &link);
        tokio::pin!(incoming, outgoing);
        let mut input_done = false;
        let mut output_done = false;
        loop {
            tokio::select! {
                result = &mut incoming, if !input_done => {
                    result?;
                    input_done = true;
                }
                result = &mut outgoing, if !output_done => {
                    result?;
                    output_done = true;
                }
                status = child.wait() => {
                    if !output_done {
                        outgoing.await?;
                    }
                    return Ok(status?.code().unwrap_or(1));
                }
            }
        }
    };
    // A terminated owning connection still removes its socket and children;
    // dropping the session kills the core child.
    let code = if ownership.owns_children() {
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            code = session => code,
            _ = terminate.recv() => Ok(128 + 15),
        }
    } else {
        session.await
    };
    events.stop().await;
    ownership.finish().await;
    code
}

/// A status frame pump that failed on the door's own I/O answers as `internal`.
#[allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
fn pump_failed(error: impl std::fmt::Display) -> Result<Value, CoreError> {
    Err(CoreError::new(Code::Internal, error.to_string()))
}

/// The caller-role verdict for `op`, off the async workers: it reads the grant store.
#[allow(clippy::result_large_err)]
async fn door_verdict(
    door: DoorCheck,
    ctx: &Ctx,
    op: &str,
    params: Value,
) -> Result<(), CoreError> {
    let (ctx, op) = (ctx.at_now(), op.to_owned());
    tokio::task::spawn_blocking(move || {
        let env = ctx.env.clone();
        door(&ctx, &env, &op, &params)
    })
    .await
    .unwrap_or_else(|e| Err(CoreError::new(Code::Internal, e.to_string())))
}

/// `admit` off the async workers: it takes locks and reads the stores.
#[allow(clippy::result_large_err)]
async fn admit_blocking(
    ctx: &Ctx,
    op: &'static str,
    params: &Value,
) -> Result<pacer_server_ops::native::task_delegation_ops::Admission, CoreError> {
    let (ctx, params) = (ctx.clone(), params.clone());
    tokio::task::spawn_blocking(move || {
        pacer_server_ops::native::workflow_steps::admit(&ctx, op, &params)
    })
    .await
    .unwrap_or_else(|e| Err(CoreError::new(Code::Internal, e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::{hello_body, natively_answered_id};
    use serde_json::{Value, json};

    #[test]
    #[allow(clippy::unwrap_used)]
    fn hello_reports_the_package_version_in_typescript_key_order() {
        let package: Value = serde_json::from_str(include_str!("../../../package.json")).unwrap();
        let keys = |body: &Value| {
            body.as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        let build = json!({"schemaVersion": 1});
        let v3 = hello_body(Some(&build)).unwrap();
        assert_eq!(v3["pacer"], package["version"]);
        // No `previous`, `previousRemovedIn` or `removedIn`: protocol 2 is gone.
        assert_eq!(
            keys(&v3),
            ["coreBuild", "protocol", "pacer", "ops", "events"]
        );
        assert_eq!(keys(&hello_body(None).unwrap())[0], "protocol");
    }

    #[test]
    fn only_null_string_and_safe_integer_ids_are_answered_natively() {
        let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
        for id in [
            "null",
            "\"a\\u0001\"",
            "0",
            "-1",
            "9007199254740991",
            "-9007199254740991",
        ] {
            assert!(natively_answered_id(&parse(id)), "{id}");
        }
        for id in [
            "9007199254740992",
            "-9007199254740993",
            "18446744073709551615",
            "1e300",
            "1.5",
            "1.0",
            "1e3",
            "100000000000000000000000",
        ] {
            assert!(!natively_answered_id(&parse(id)), "{id}");
        }
        assert!(!natively_answered_id(&json!([1])));
    }
}
