//! The two fixed local model servers the connect flow probes (Ollama on 11434,
//! LM Studio on 1234). Both are loopback `http`, so B15 allows them.

use crate::discover::{Discovery, discover_models};
use crate::net::{MAX_BODY, Transport, UreqTransport};
use pacer_foundation::Ctx;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalServer {
    pub provider: &'static str,
    pub name: &'static str,
    pub base_url: String,
}

const FIXED: [(&str, &str, u16); 2] =
    [("ollama", "Ollama", 11434), ("lmstudio", "LM Studio", 1234)];

/// The probe deadline: a machine with no local server answers "refused" at once.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Test builds honor `PACER_TEST_LOCAL_SERVER_PORTS` (`<ollama>,<lmstudio>`);
/// anything malformed keeps both fixed ports.
#[allow(unused_variables)]
fn ports(ctx: &Ctx) -> [u16; 2] {
    #[cfg(any(test, feature = "test-seams"))]
    if let Some(value) = ctx.env.get("PACER_TEST_LOCAL_SERVER_PORTS") {
        let parsed: Option<Vec<u16>> = value
            .split(',')
            .map(|p| {
                p.bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| p.parse().ok())
                    .flatten()
                    .filter(|&port| port > 0)
            })
            .collect();
        if let Some([a, b]) = parsed.as_deref() {
            return [*a, *b];
        }
    }
    [FIXED[0].2, FIXED[1].2]
}

#[must_use]
pub fn local_servers(ctx: &Ctx) -> Vec<LocalServer> {
    FIXED
        .iter()
        .zip(ports(ctx))
        .map(|((provider, name, _), port)| LocalServer {
            provider,
            name,
            base_url: format!("http://127.0.0.1:{port}/v1"),
        })
        .collect()
}

/// The first model the running Ollama server at `OLLAMA_HOST` lists, or `None` (`ollamaModel` in
/// `src/install/init.ts`): a bare host gets `http://` and port 11434, `/api/tags` is asked with a
/// 5 s deadline and no redirect, and any failure reads as "no model". Blocking: call it from
/// `spawn_blocking`.
#[must_use]
pub fn ollama_first_model(ctx: &Ctx) -> Option<String> {
    let host = ctx
        .env
        .get("OLLAMA_HOST")
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .unwrap_or("http://127.0.0.1:11434");
    let bare = !host.contains("://");
    let mut url = url::Url::parse(&if bare {
        format!("http://{host}")
    } else {
        host.to_owned()
    })
    .ok()?;
    if bare && url.port().is_none() {
        url.set_port(Some(11434)).ok()?;
    }
    url.set_path("/api/tags");
    let reply = UreqTransport
        .get(url.as_str(), None, Duration::from_secs(5), MAX_BODY)
        .ok()?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let body: Value = serde_json::from_slice(&reply.body).ok()?;
    body["models"].as_array()?.iter().find_map(|model| {
        model["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    })
}

/// Probe both servers at once. Blocking: call from `spawn_blocking`.
#[must_use]
pub fn probe_local(servers: &[LocalServer]) -> Vec<Discovery> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = servers
            .iter()
            .map(|s| scope.spawn(|| discover_models(&s.base_url, None, PROBE_TIMEOUT)))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| Discovery::Failed {
                    error: "unreachable",
                    detail: "Endpoint unreachable. Check the URL and try again.".into(),
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};

    /// A server that answers the next request with `status` and `body`; returns `host:port`.
    fn serve_once(status: &'static str, body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        addr
    }

    fn ctx(host: Option<&str>) -> Ctx {
        let env: HashMap<String, String> = host
            .map(|h| ("OLLAMA_HOST".to_owned(), h.to_owned()))
            .into_iter()
            .collect();
        Ctx::with("/tmp".into(), "/tmp/pacer".into(), env, 0.0)
    }

    #[test]
    fn the_first_named_model_is_the_answer() {
        let body = r#"{"models":[{"x":1},{"name":""},{"name":"llama3:8b"},{"name":"b"}]}"#;
        // A bare `host:port` is read as `http://host:port`.
        let host = serve_once("200 OK", body);
        assert_eq!(
            ollama_first_model(&ctx(Some(&format!(" {host} ")))),
            Some("llama3:8b".into())
        );
    }

    #[test]
    fn anything_else_is_no_model() {
        let host = serve_once("500 Internal Server Error", r#"{"models":[{"name":"a"}]}"#);
        assert_eq!(ollama_first_model(&ctx(Some(&host))), None);
        let host = serve_once("200 OK", r#"{"models":"none"}"#);
        assert_eq!(ollama_first_model(&ctx(Some(&host))), None);
        let host = serve_once("200 OK", "not json");
        assert_eq!(ollama_first_model(&ctx(Some(&host))), None);
        assert_eq!(ollama_first_model(&ctx(Some("http://"))), None);
    }
}
