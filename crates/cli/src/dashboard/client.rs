//! The dashboard's data plane: a [`DashClient`] over the CLI's v3 [`Client`],
//! the human session exchange it carries, and the SSE `/v3/events` subscription
//! (`src/dashboard/client.ts`, `src/dashboard/controller.ts`).

use crate::client::{ApiError, Client};
use pacer_tui::controller::{DashClient, DashError};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const DEFAULT_PORT: &str = "4317";
const READ_TIMEOUT_MS: u64 = 300;

/// A `DashClient` backed by the CLI's HTTP/in-process v3 client.
pub struct CliDashClient {
    inner: Client,
}

impl CliDashClient {
    pub fn new(inner: Client) -> Self {
        Self { inner }
    }
}

fn to_dash(error: ApiError) -> DashError {
    if matches!(error.code.as_str(), "unavailable" | "timeout") {
        DashError::transport(error.message)
    } else {
        DashError {
            code: error.code,
            message: error.message,
            hint: error.hint,
        }
    }
}

impl DashClient for CliDashClient {
    fn call(&self, op: &str, params: Value) -> Result<Value, DashError> {
        self.inner.call(op, params).map_err(to_dash)
    }
    fn snapshot(&self) -> Result<Value, DashError> {
        self.inner.snapshot().map_err(to_dash)
    }
    fn supports(&self, _op: &str) -> bool {
        true
    }
    fn hello(&self) -> Result<Value, DashError> {
        self.inner.hello().map_err(to_dash)
    }
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
}

/// A shareable handle so the controller and the notifier heartbeat can use the
/// same client without moving it.
pub struct SharedClient<C>(Arc<std::sync::Mutex<C>>);

impl<C> Clone for SharedClient<C> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<C: DashClient> SharedClient<C> {
    pub fn new(inner: C) -> Self {
        Self(Arc::new(std::sync::Mutex::new(inner)))
    }
    pub fn with<R>(&self, f: impl FnOnce(&C) -> R) -> Result<R, DashError> {
        self.0
            .lock()
            .map(|guard| f(&*guard))
            .map_err(|_| DashError::transport("lock poisoned"))
    }
}

impl<C: DashClient> DashClient for SharedClient<C> {
    fn call(&self, op: &str, params: Value) -> Result<Value, DashError> {
        self.with(|client| client.call(op, params))?
    }
    fn snapshot(&self) -> Result<Value, DashError> {
        self.with(DashClient::snapshot)?
    }
    fn supports(&self, op: &str) -> bool {
        self.with(|client| client.supports(op)).unwrap_or(false)
    }
    fn hello(&self) -> Result<Value, DashError> {
        self.with(DashClient::hello)?
    }
    fn kind(&self) -> &'static str {
        self.with(DashClient::kind).unwrap_or("inprocess")
    }
}

/// A cancellable SSE subscription from a snapshot cursor. The reader is
/// best-effort: a missing or flaky event stream never stops the dashboard,
/// which also refreshes on a timer.
pub struct Subscription {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Subscribe to `/v3/events?since=<seq>` and deliver each `data:` payload to
/// `on_event`. Uses the loopback token from `PACER_HOME/token` when present.
pub fn subscribe(
    env: &HashMap<String, String>,
    pacer_home: &std::path::Path,
    since: u64,
    on_event: impl Fn(Value) + Send + 'static,
) -> Subscription {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let port = env
        .get("PACER_PORT")
        .map_or(DEFAULT_PORT, String::as_str)
        .to_owned();
    let bearer = std::fs::read_to_string(pacer_home.join("token"))
        .unwrap_or_default()
        .trim()
        .to_owned();
    let handle = thread::spawn(move || {
        let address = format!("127.0.0.1:{port}");
        let Ok(addrs) = address.to_socket_addrs() else {
            return;
        };
        let Some(addr) = addrs.into_iter().next() else {
            return;
        };
        let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(READ_TIMEOUT_MS)));
        let request = format!(
            "GET /v3/events?since={since} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {bearer}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        );
        let mut stream = stream;
        if stream.write_all(request.as_bytes()).is_err() {
            return;
        }
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while !thread_stop.load(Ordering::SeqCst) {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if let Some(payload) = line.strip_prefix("data:") {
                        let payload = payload.trim();
                        if let Ok(value) = serde_json::from_str::<Value>(payload) {
                            on_event(value);
                        }
                    }
                }
                Err(_) => continue,
            }
        }
    });
    Subscription {
        stop,
        handle: Some(handle),
    }
}
