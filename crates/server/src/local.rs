//! In-process v3 client. It speaks the same JSON-RPC frames as `pacer api
//! --stdio` over a `duplex` pair, so native operations are shared exactly.
//! No TypeScript core is started; forwarded operations have no reply.
#![allow(clippy::result_large_err)] // CoreError is part of the public API by value.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc as tokio_mpsc,
};

#[cfg(test)]
mod tests;

/// Who is calling through this connection. Only `human` asserts a session caller.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalCaller {
    pub human: bool,
}

type Reply = Result<Value, CoreError>;

struct Request {
    id: u64,
    line: Vec<u8>,
    reply: std_mpsc::Sender<Reply>,
}

/// A synchronous client backed by a dedicated current-thread runtime.
pub struct LocalClient {
    requests: tokio_mpsc::UnboundedSender<Request>,
    next_id: AtomicU64,
    caller_auth: Option<&'static str>,
}

impl std::fmt::Debug for LocalClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalClient")
            .field("caller_auth", &self.caller_auth)
            .finish_non_exhaustive()
    }
}

fn code_from_str(name: &str) -> Code {
    match name {
        "unknown_op" => Code::UnknownOp,
        "unknown_task" => Code::UnknownTask,
        "invalid_input" => Code::InvalidInput,
        "unknown_executor" => Code::UnknownExecutor,
        "conflict" => Code::Conflict,
        "not_allowed" => Code::NotAllowed,
        "not_found" => Code::NotFound,
        "too_large" => Code::TooLarge,
        "internal" => Code::Internal,
        "unavailable" => Code::Unavailable,
        "rate_limited" => Code::RateLimited,
        "plugin_timeout" => Code::PluginTimeout,
        "plugin_unavailable" => Code::PluginUnavailable,
        "plugin_refused" => Code::PluginRefused,
        "capability_denied" => Code::CapabilityDenied,
        "unknown_plugin" => Code::UnknownPlugin,
        _ => Code::Internal,
    }
}

fn reply_from(value: &Value) -> Reply {
    if let Some(error) = value.get("error") {
        let data = error.get("data");
        let name = data
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let mut core = CoreError::new(
            code_from_str(name),
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("local operation failed"),
        );
        if let Some(hint) = data
            .and_then(|d| d.get("hint"))
            .and_then(Value::as_str)
            .filter(|hint| !hint.is_empty())
        {
            core = core.hint(hint);
        }
        return Err(core);
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

impl LocalClient {
    /// Start a connection with an explicit (sandbox) environment.
    pub fn start(
        core: Vec<String>,
        env: HashMap<String, String>,
        caller: LocalCaller,
    ) -> io::Result<Self> {
        let caller_auth = caller.human.then_some("session");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (requests, mut rx) = tokio_mpsc::unbounded_channel::<Request>();
        let core_env = env.clone();
        let thread_core = core.clone();
        std::thread::Builder::new()
            .name("pacer-local-client".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let (mut to_proxy, proxy_input) = tokio::io::duplex(1 << 20);
                    let (proxy_output, from_proxy) = tokio::io::duplex(1 << 20);
                    tokio::spawn(crate::proxy_io(
                        thread_core,
                        core_env,
                        BufReader::new(proxy_input),
                        proxy_output,
                        caller_auth,
                    ));
                    let mut replies = BufReader::new(from_proxy);
                    let mut line = Vec::new();
                    let mut pending: HashMap<u64, std_mpsc::Sender<Reply>> = HashMap::new();
                    loop {
                        tokio::select! {
                            request = rx.recv() => {
                                let Some(request) = request else { break; };
                                pending.insert(request.id, request.reply);
                                if to_proxy.write_all(&request.line).await.is_err()
                                    || to_proxy.flush().await.is_err()
                                {
                                    break;
                                }
                            }
                            read = replies.read_until(b'\n', &mut line) => {
                                match read {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {
                                        if let Ok(value) = serde_json::from_slice::<Value>(&line)
                                            && let Some(id) = value.get("id").and_then(Value::as_u64)
                                            && let Some(sender) = pending.remove(&id)
                                        {
                                            let _ = sender.send(reply_from(&value));
                                        }
                                        line.clear();
                                    }
                                }
                            }
                        }
                    }
                    let _ = to_proxy.shutdown().await;
                });
            })?;
        let client = Self {
            requests,
            next_id: AtomicU64::new(1),
            caller_auth,
        };
        client
            .hello()
            .map_err(|error| io::Error::other(error.message))?;
        Ok(client)
    }

    fn request(&self, method: &str, params: Value) -> Reply {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        line.push(b'\n');
        let (tx, rx) = std_mpsc::channel();
        self.requests
            .send(Request {
                id,
                line,
                reply: tx,
            })
            .map_err(|_| CoreError::new(Code::Unavailable, "local transport is closed"))?;
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(reply) => reply,
            Err(std_mpsc::RecvTimeoutError::Timeout) => Err(CoreError::new(
                Code::PluginTimeout,
                "local operation timed out",
            )),
            Err(std_mpsc::RecvTimeoutError::Disconnected) => Err(CoreError::new(
                Code::Unavailable,
                "local transport is closed",
            )),
        }
    }

    pub fn hello(&self) -> Reply {
        self.request("hello", json!({"protocol": 3}))
    }

    pub fn call(&self, op: &str, params: Value) -> Reply {
        self.request(op, params)
    }

    #[cfg(test)]
    pub fn debug_caller_auth(&self) -> Option<&'static str> {
        self.caller_auth
    }
}

/// Build an explicit context for one connection, without touching process env.
pub fn ctx_for(env: &HashMap<String, String>) -> Ctx {
    let home = env
        .get("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let pacer_home = env
        .get("PACER_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"));
    Ctx::with(
        home,
        pacer_home,
        env.clone(),
        pacer_foundation::ctx::unix_now(),
    )
}
