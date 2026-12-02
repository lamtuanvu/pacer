//! The v3 client: HTTP to a healthy service, in-process otherwise
//! (`src/api/client.ts` and `src/dashboard/client.ts`).

#[cfg(test)]
mod tests;

use pacer_foundation::Ctx;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::IsTerminal,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::OnceLock,
    time::Duration,
};

const DEFAULT_PORT: &str = "4317";
const HELLO_TIMEOUT_MS: u64 = 300;
const REQUEST_TIMEOUT_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy)]
pub struct ConnectOpts {
    pub allow_fallback: bool,
    pub timeout_ms: Option<u64>,
}

impl Default for ConnectOpts {
    fn default() -> Self {
        Self {
            allow_fallback: true,
            timeout_ms: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub reason: Option<String>,
}

impl ApiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
            reason: None,
        }
    }

    pub fn with_hint(mut self, hint: &str) -> Self {
        if !hint.is_empty() {
            self.hint = Some(hint.into());
        }
        self
    }

    pub fn with_reason(mut self, reason: &str) -> Self {
        if !reason.is_empty() {
            self.reason = Some(reason.into());
        }
        self
    }
}

impl From<pacer_foundation::api::CoreError> for ApiError {
    fn from(error: pacer_foundation::api::CoreError) -> Self {
        Self {
            code: serde_json::to_value(error.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "internal".into()),
            message: error.message,
            hint: error.hint,
            reason: error
                .data
                .as_ref()
                .and_then(|data| data.get("reason"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }
}

pub enum Transport {
    Http {
        base: String,
        bearer: String,
        session: OnceLock<Option<String>>,
    },
    Local(pacer_server::local::LocalClient),
}

pub struct Client {
    transport: Transport,
    local_human: bool,
    timeout_ms: u64,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("kind", &self.kind())
            .field("local_human", &self.local_human)
            .finish_non_exhaustive()
    }
}

fn fallback_error() -> ApiError {
    ApiError::new("not_allowed", "The selected service is unavailable")
        .with_hint("Start pacer serve on the selected PACER_PORT; local fallback is disabled.")
}

fn core_argv(env: &HashMap<String, String>) -> Vec<String> {
    env.get("PACER_CORE_ARGV")
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .filter(|argv| !argv.is_empty())
        .unwrap_or_else(|| vec!["/nonexistent/pacer-core".into()])
}

impl Client {
    pub fn connect(ctx: &Ctx, opts: ConnectOpts) -> Result<Client, ApiError> {
        let env = &ctx.env;
        let port = env.get("PACER_PORT").map_or(DEFAULT_PORT, String::as_str);
        let base = format!("http://127.0.0.1:{port}");
        let timeout_ms = opts.timeout_ms.unwrap_or(REQUEST_TIMEOUT_MS);
        let human = local_human(env, std::io::stdin().is_terminal());
        let grant = env
            .get("PACER_WORK_GRANT")
            .or_else(|| env.get("PACER_RUN_GRANT"));
        if let Some(bearer) = grant {
            return Ok(Self::http(base, bearer.clone(), human, timeout_ms));
        }
        if env
            .get("PACER_ROLE")
            .is_some_and(|role| role == "orchestrator")
        {
            return Err(ApiError::new(
                "not_allowed",
                "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT",
            ));
        }
        if env.get("PACER_ROLE").is_some_and(|role| role == "executor") {
            return Err(ApiError::new(
                "not_allowed",
                "Executor client requires a scoped work grant",
            ));
        }
        let local = || -> Result<Client, ApiError> {
            if !opts.allow_fallback {
                return Err(fallback_error());
            }
            let local = pacer_server::local::LocalClient::start(
                core_argv(env),
                env.clone(),
                pacer_server::local::LocalCaller { human },
            )
            .map_err(|error| ApiError::new("unavailable", error.to_string()))?;
            Ok(Client {
                transport: Transport::Local(local),
                local_human: human,
                timeout_ms,
            })
        };
        if env.get("PACER_API").is_some_and(|v| v == "inprocess") {
            return local();
        }
        let token = fs::read_to_string(ctx.pacer_home.join("token"))
            .ok()
            .map(|token| token.trim().to_owned())
            .unwrap_or_default();
        if token.is_empty() {
            return local();
        }
        let live = health(&base, HELLO_TIMEOUT_MS);
        if live {
            Ok(Self::http(base, token, human, timeout_ms))
        } else {
            local()
        }
    }

    fn http(base: String, bearer: String, local_human: bool, timeout_ms: u64) -> Client {
        Client {
            transport: Transport::Http {
                base,
                bearer,
                session: OnceLock::new(),
            },
            local_human,
            timeout_ms,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self.transport {
            Transport::Http { .. } => "http",
            Transport::Local(_) => "inprocess",
        }
    }

    fn session(&self) -> Option<String> {
        let Transport::Http {
            base,
            bearer,
            session,
        } = &self.transport
        else {
            return None;
        };
        if !self.local_human {
            return None;
        }
        if let Some(existing) = session.get() {
            return existing.clone();
        }
        let (_status, headers, _) = post(
            base,
            "/v3/session/exchange",
            bearer,
            None,
            "",
            self.timeout_ms,
        )
        .ok()?;
        let value = headers
            .get("set-cookie")
            .and_then(|cookie| {
                cookie
                    .split(';')
                    .find_map(|part| part.trim().strip_prefix("pacer_session="))
            })
            .filter(|session| session.len() == 64)
            .map(str::to_owned);
        let _ = session.set(value.clone());
        value
    }

    fn api_get(&self, path: &str) -> Result<(u16, HashMap<String, String>, String), ApiError> {
        let Transport::Http { base, bearer, .. } = &self.transport else {
            return Err(ApiError::new(
                "internal",
                "HTTP request on a local transport",
            ));
        };
        let (status, headers, body) = get(base, path, bearer, self.timeout_ms)?;
        Ok((status, headers, body))
    }

    /// The v3 HTTP route takes the parameters as the request body itself
    /// (`src/dashboard/client.ts:30`), not wrapped in a `params` field.
    fn api_post(&self, path: &str, body: Value) -> Result<Value, ApiError> {
        let Transport::Http { base, bearer, .. } = &self.transport else {
            return Err(ApiError::new(
                "internal",
                "HTTP request on a local transport",
            ));
        };
        let session = self.session();
        let (status, _, text) = post(
            base,
            path,
            bearer,
            session.as_deref(),
            &body.to_string(),
            self.timeout_ms,
        )?;
        service_reply(status, &text)
    }

    pub fn hello(&self) -> Result<Value, ApiError> {
        match &self.transport {
            Transport::Http { .. } => {
                let (status, _, text) = self.api_get("/v3/hello")?;
                service_reply(status, &text)
            }
            Transport::Local(local) => local.hello().map_err(Into::into),
        }
    }

    pub fn call(&self, op: &str, params: Value) -> Result<Value, ApiError> {
        match &self.transport {
            Transport::Http { .. } => {
                let body = self.api_post(&format!("/v3/ops/{}", urlencoding(op)), params)?;
                Ok(body.get("result").cloned().unwrap_or(Value::Null))
            }
            Transport::Local(local) => local.call(op, params).map_err(Into::into),
        }
    }
}

fn service_reply(status: u16, text: &str) -> Result<Value, ApiError> {
    if !(200..300).contains(&status) {
        if let Ok(value) = serde_json::from_str::<Value>(text)
            && let Some(error) = value.get("error")
        {
            return Err(ApiError::new(
                error
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("internal"),
                error.get("message").and_then(Value::as_str).unwrap_or(text),
            )
            .with_hint(
                error
                    .get("hint")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
            .with_reason(
                error
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ));
        }
        let code = if status == 401 || status == 403 {
            "not_allowed"
        } else {
            "internal"
        };
        return Err(ApiError::new(
            code,
            format!("pacer serve: HTTP {status} {text}"),
        ));
    }
    serde_json::from_str(text)
        .map_err(|error| ApiError::new("internal", format!("invalid service reply: {error}")))
}

fn connect(base: &str, timeout_ms: u64) -> Result<(TcpStream, String), ApiError> {
    let authority = base.strip_prefix("http://").unwrap_or(base);
    let host = authority.split(':').next().unwrap_or("127.0.0.1");
    let port = authority
        .rsplit(':')
        .next()
        .unwrap_or(DEFAULT_PORT)
        .parse::<u16>()
        .unwrap_or(4317);
    let timeout = Duration::from_millis(timeout_ms);
    let stream = TcpStream::connect_timeout(
        &format!("{host}:{port}")
            .to_socket_addrs()
            .map_err(|error| ApiError::new("unavailable", error.to_string()))?
            .next()
            .ok_or_else(|| ApiError::new("unavailable", "no loopback address"))?,
        timeout,
    )
    .map_err(|error| ApiError::new("unavailable", error.to_string()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok((stream, format!("{host}:{port}")))
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        ApiError::new("unavailable", error.to_string())
    }
}

fn parse_response(mut bytes: Vec<u8>) -> Result<(u16, HashMap<String, String>, String), ApiError> {
    let split = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| ApiError::new("internal", "truncated HTTP response"))?;
    let head = String::from_utf8_lossy(&bytes[..split]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    let mut headers = HashMap::new();
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let body = bytes.split_off(split + 4);
    let text = if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.contains("chunked"))
    {
        let mut out = Vec::new();
        let mut rest = body.as_slice();
        while let Some(pos) = rest.windows(2).position(|w| w == b"\r\n") {
            let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..pos]).trim(), 16)
                .unwrap_or(0);
            rest = &rest[pos + 2..];
            if size == 0 || rest.len() < size {
                break;
            }
            out.extend_from_slice(&rest[..size]);
            rest = &rest[size..];
            if rest.starts_with(b"\r\n") {
                rest = &rest[2..];
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    } else {
        String::from_utf8_lossy(&body).into_owned()
    };
    Ok((status, headers, text))
}

/// Loopback HTTP/1.1, used for the 300 ms health probe.
fn health(base: &str, timeout_ms: u64) -> bool {
    let Ok((mut stream, authority)) = connect(base, timeout_ms) else {
        return false;
    };
    let request = format!(
        "GET /health HTTP/1.1\r\nHost: {authority}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut bytes = Vec::new();
    if stream.read_to_end(&mut bytes).is_err() {
        return false;
    }
    let Ok((status, headers, _)) = parse_response(bytes) else {
        return false;
    };
    status == 200 && headers.get("x-pacer").map(String::as_str) == Some("1")
}

fn get(
    base: &str,
    path: &str,
    bearer: &str,
    timeout_ms: u64,
) -> Result<(u16, HashMap<String, String>, String), ApiError> {
    let (mut stream, authority) = connect(base, timeout_ms)?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {bearer}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    parse_response(bytes)
}

fn post(
    base: &str,
    path: &str,
    bearer: &str,
    session: Option<&str>,
    body: &str,
    timeout_ms: u64,
) -> Result<(u16, HashMap<String, String>, String), ApiError> {
    let (mut stream, authority) = connect(base, timeout_ms)?;
    let session_header = session
        .map(|session| format!("X-Pacer-Session: {session}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\n{session_header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes())?;
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    parse_response(bytes)
}

fn urlencoding(op: &str) -> String {
    let mut out = String::new();
    for byte in op.bytes() {
        if byte.is_ascii_alphanumeric() || b".-_~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `serviceEndpoint` (`src/commands/service-endpoint.ts:9-16`): the base URL
/// and owner token for raw HTTP/WebSocket commands. No local fallback.
pub fn service_endpoint(env: &HashMap<String, String>) -> Result<(String, String), ApiError> {
    let ctx = crate::commands::ctx(env);
    let client = Client::connect(
        &ctx,
        ConnectOpts {
            allow_fallback: false,
            timeout_ms: None,
        },
    )?;
    let hello = client.hello()?;
    let protocol = hello
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if client.kind() != "http" || !protocol.starts_with("3.") {
        return Err(ApiError::new(
            "not_allowed",
            "A running protocol v3 service is required",
        ));
    }
    let token = fs::read_to_string(ctx.pacer_home.join("token"))
        .map_err(|error| {
            ApiError::new("internal", format!("could not read service token: {error}"))
        })?
        .trim()
        .to_owned();
    let port = env.get("PACER_PORT").map_or(DEFAULT_PORT, String::as_str);
    Ok((format!("http://127.0.0.1:{port}"), token))
}

/// `localHuman` (`src/messaging/participants.ts:33-37`).
pub fn local_human(env: &HashMap<String, String>, stdin_tty: bool) -> bool {
    if env
        .get("PACER_ROLE")
        .is_some_and(|role| role == "orchestrator")
        || env.contains_key("PACER_RUN_GRANT")
    {
        return false;
    }
    let planner = env.keys().any(|key| {
        matches!(
            key.as_str(),
            "CLAUDECODE" | "CODEX_THREAD_ID" | "CODEX_SANDBOX" | "PACER_PLANNER_SESSION"
        )
    });
    stdin_tty && !planner && env.get("PACER_ROLE").is_none_or(|role| role != "executor")
}
