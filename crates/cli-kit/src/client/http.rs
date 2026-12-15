//! Loopback HTTP to the service. The base is always `http://127.0.0.1:<port>`: the host is never
//! read from the environment, so a bearer cannot be sent to another machine. No redirects, no proxy.
use super::{Hello, PROTOCOL};
use crate::error::{CliError, code_from_name};
use pacer_foundation::api::Code;
use serde_json::Value;
use std::time::Duration;

const MAX_BODY: u64 = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct Http {
    base: String,
    bearer: String,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

#[derive(Debug, PartialEq, Eq)]
enum Probe {
    Up,
    Slow,
    Down,
}

fn failed() -> CliError {
    CliError::new(Code::Internal, "Service request failed")
}

impl Http {
    pub fn new(base: String, bearer: String) -> Self {
        Self { base, bearer }
    }

    /// `GET /health` answers 200 with `X-Pacer: 1` within `timeout`.
    pub fn probe(base: &str, timeout: Duration) -> bool {
        Self::probe_once(base, timeout) == Probe::Up
    }

    /// Like `probe`, but a service that accepts the connection and does not answer in time
    /// (a host under load) gets `tries` attempts. A refused connection or a wrong answer ends
    /// at once, so a service that is not there costs no wait.
    pub fn probe_patient(base: &str, timeout: Duration, tries: u32) -> bool {
        for _ in 0..tries.max(1) {
            match Self::probe_once(base, timeout) {
                Probe::Up => return true,
                Probe::Slow => {}
                Probe::Down => return false,
            }
        }
        false
    }

    fn probe_once(base: &str, timeout: Duration) -> Probe {
        match agent(timeout).get(format!("{base}/health")).call() {
            Ok(response)
                if response.status().as_u16() == 200
                    && response.headers().get("x-pacer").is_some_and(|v| v == "1") =>
            {
                Probe::Up
            }
            Err(ureq::Error::Timeout(_)) => Probe::Slow,
            _ => Probe::Down,
        }
    }

    fn finish(mut response: ureq::http::Response<ureq::Body>) -> Result<Value, CliError> {
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
            .map_err(|_| failed())?;
        if (200..300).contains(&status) {
            return serde_json::from_str(&text).map_err(|_| failed());
        }
        // 401 and other pre-routing failures have plain-text bodies.
        if let Some(error) = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|body| body.get("error").cloned())
        {
            let text_of = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_owned);
            let mut out = CliError::new(
                code_from_name(text_of("code").as_deref().unwrap_or("internal")),
                text_of("message").unwrap_or_default(),
            );
            out.hint = text_of("hint");
            return Err(out);
        }
        let code = if status == 401 || status == 403 {
            Code::NotAllowed
        } else {
            Code::Internal
        };
        Err(CliError::new(
            code,
            format!("pacer serve: HTTP {status} {}", text.trim())
                .trim()
                .to_owned(),
        ))
    }

    fn get(&self, path: &str, timeout: Duration) -> Result<Value, CliError> {
        let response = agent(timeout)
            .get(format!("{}{path}", self.base))
            .header("authorization", format!("Bearer {}", self.bearer))
            .header("x-pacer-client", "cli")
            .call()
            .map_err(|_| failed())?;
        Self::finish(response)
    }

    pub fn hello(&self, timeout: Duration) -> Result<Hello, CliError> {
        let body = self.get("/v3/hello", timeout)?;
        let protocol = body
            .get("protocol")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let ops = body
            .get("ops")
            .and_then(Value::as_array)
            .map(|ops| {
                ops.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        debug_assert!(PROTOCOL.ends_with('.'));
        Ok(Hello { protocol, ops })
    }

    /// Dropping the future shuts down the request's socket, including an in-flight read.
    pub async fn call_cancellable(
        &self,
        op: &'static str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CliError> {
        struct Shutdown(Option<ureq::Agent>);
        impl Drop for Shutdown {
            fn drop(&mut self) {
                if let Some(agent) = self.0.take() {
                    agent.shutdown();
                }
            }
        }
        let agent = agent(timeout);
        let _shutdown = Shutdown(Some(agent.clone()));
        let http = self.clone();
        tokio::task::spawn_blocking(move || http.call_with_session(op, &params, agent, None))
            .await
            .map_err(|_| failed())?
    }

    pub fn call_as_human(
        &self,
        op: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, CliError> {
        let exchange = agent(timeout)
            .post(format!("{}/v3/session/exchange?for=terminal", self.base))
            .header("authorization", format!("Bearer {}", self.bearer))
            .send("");
        let session = exchange
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| {
                let cookie = r.headers().get("set-cookie")?.to_str().ok()?;
                let tail = cookie.split("pacer_session=").nth(1)?;
                let token = tail.get(..64)?;
                token
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    .then(|| token.to_owned())
            });
        let result = self.call_session(op, params, agent(timeout), session.as_deref());
        if let Some(session) = session {
            let _ = agent(Duration::from_secs(5))
                .post(format!("{}/v3/session/end", self.base))
                .header("authorization", format!("Bearer {}", self.bearer))
                .header("x-pacer-session", session)
                .send("");
        }
        result
    }

    fn call_session(
        &self,
        op: &str,
        params: &Value,
        agent: ureq::Agent,
        session: Option<&str>,
    ) -> Result<Value, CliError> {
        let body = serde_json::to_string(params).map_err(|_| failed())?;
        let mut request = agent.post(format!("{}/v3/ops/{}", self.base, encode(op)));
        if let Some(session) = session {
            request = request.header("x-pacer-session", session);
        }
        let response = request
            .header("authorization", format!("Bearer {}", self.bearer))
            .header("x-pacer-client", "cli")
            .content_type("application/json")
            .send(&body)
            .map_err(|_| failed())?;
        let mut value = Self::finish(response)?;
        Ok(value
            .get_mut("result")
            .map(Value::take)
            .unwrap_or(Value::Null))
    }

    /// Derive a local-human session using the existing bearer-authenticated exchange.
    /// Keep it in memory for this one explicit human action; never grant a task this route.
    pub fn human_call(
        &self,
        op: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, CliError> {
        let response = agent(timeout)
            .post(format!("{}/v3/session/exchange", self.base))
            .header("authorization", format!("Bearer {}", self.bearer))
            .header("x-pacer-client", "cli")
            .send_empty()
            .map_err(|_| failed())?;
        if response.status().as_u16() != 204 {
            Self::finish(response)?;
            return Err(failed());
        }
        let session = response
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("pacer_session="))
            .and_then(|s| s.split(';').next())
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(failed)?
            .to_owned();
        self.call_with_session(op, params, agent(timeout), Some(&session))
    }
    pub fn call(&self, op: &str, params: &Value, timeout: Duration) -> Result<Value, CliError> {
        self.call_with_session(op, params, agent(timeout), None)
    }
    fn call_with_session(
        &self,
        op: &str,
        params: &Value,
        agent: ureq::Agent,
        session: Option<&str>,
    ) -> Result<Value, CliError> {
        let body = serde_json::to_string(params).map_err(|_| failed())?;
        let mut request = agent
            .post(format!("{}/v3/ops/{}", self.base, encode(op)))
            .content_type("application/json");
        if let Some(session) = session {
            // Cookie authority is the existing human route, including when the
            // service inherited a planner identity. Its Origin/client checks remain.
            request = request
                .header("cookie", format!("pacer_session={session}"))
                .header("origin", &self.base)
                .header("x-pacer-client", "app");
        } else {
            request = request
                .header("authorization", format!("Bearer {}", self.bearer))
                .header("x-pacer-client", "cli");
        }
        let response = request.send(&body).map_err(|_| failed())?;
        let mut value = Self::finish(response)?;
        Ok(value
            .get_mut("result")
            .map(Value::take)
            .unwrap_or(Value::Null))
    }
}

/// `encodeURIComponent` for an operation name.
fn encode(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    struct Peer(Option<std::thread::JoinHandle<()>>);
    impl Drop for Peer {
        fn drop(&mut self) {
            if let Some(thread) = self.0.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    fn a_slow_service_is_probed_again_and_a_missing_one_is_not_waited_for() {
        // Answers the second request only: the first one times out.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let peer = std::thread::spawn(move || {
            let mut held = Vec::new();
            for round in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                if round == 0 {
                    held.push(stream);
                    continue;
                }
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf).unwrap();
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nX-Pacer: 1\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        assert!(Http::probe_patient(&base, Duration::from_millis(200), 3));
        peer.join().unwrap();

        // Nothing listens: the first refusal ends the probe, however many tries are allowed.
        let closed = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let gone = format!("http://127.0.0.1:{}", closed.local_addr().unwrap().port());
        drop(closed);
        let started = std::time::Instant::now();
        assert!(!Http::probe_patient(&gone, Duration::from_secs(2), 5));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_service_that_never_answers_gets_every_try_and_no_more() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let started = std::time::Instant::now();
        assert!(!Http::probe_patient(&base, Duration::from_millis(150), 3));
        assert!(started.elapsed() >= Duration::from_millis(400));
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(listener);
    }

    #[test]
    fn cancelling_an_observation_closes_the_socket_without_process_exit() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let (tx, closed) = mpsc::channel();
        let _peer = Peer(Some(std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => return,
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0; 4096];
            let mut bytes = Vec::new();
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    return;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            // Drain the complete body so the next read detects the cancelled socket.
            let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let head = String::from_utf8_lossy(&bytes[..split]);
            let length: usize = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|s| s.trim().parse().unwrap())
                })
                .unwrap();
            while bytes.len() < split + length {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    return;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            let result = stream.read(&mut buf);
            let _ = tx.send(matches!(result, Ok(0)));
            let _ = stream.write_all(b"closed");
        })));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let http = Http::new(format!("http://127.0.0.1:{port}"), "fixture".into());
        let timed = runtime.block_on(tokio_timeout(&http));
        assert!(timed);
        assert!(closed.recv_timeout(Duration::from_secs(1)).unwrap());
    }
    async fn tokio_timeout(http: &Http) -> bool {
        tokio::time::timeout(
            Duration::from_millis(200),
            http.call_cancellable(
                "task.get",
                serde_json::json!({"id":"fixture"}),
                Duration::from_secs(15),
            ),
        )
        .await
        .is_err()
    }
}
