//! The two fixed local model servers the connect flow probes (Ollama on 11434,
//! LM Studio on 1234). Both are loopback `http`, so B15 allows them.

use crate::discover::{Discovery, discover_models};
use crate::net::{MAX_BODY, ProxiedTransport, Transport};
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
    let reply = ProxiedTransport(proxy_for(ctx, &url))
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

/// The proxy `fetch` would use for `url`: `HTTP_PROXY` or `HTTPS_PROXY` (either case) by scheme,
/// unless `NO_PROXY` (a comma list of hosts, domain suffixes, `host:port` or `*`) excludes it.
fn proxy_for(ctx: &Ctx, url: &url::Url) -> Option<String> {
    let var = |name: &str| {
        [name.to_owned(), name.to_lowercase()].iter().find_map(|n| {
            ctx.env
                .get(n)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
    };
    let proxy = var(if url.scheme() == "https" {
        "HTTPS_PROXY"
    } else {
        "HTTP_PROXY"
    })?;
    let host = url
        .host_str()?
        .trim_matches(|c| c == '[' || c == ']')
        .to_lowercase();
    let port = url.port_or_known_default();
    let excluded = var("NO_PROXY").is_some_and(|list| {
        list.split(',')
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty())
            .any(|entry| {
                if entry == "*" {
                    return true;
                }
                let (name, entry_port) = match entry.rsplit_once(':') {
                    Some((n, p)) if p.parse::<u16>().is_ok() && !n.contains(':') => {
                        (n.to_owned(), p.parse::<u16>().ok())
                    }
                    _ => (entry.clone(), None),
                };
                if entry_port.is_some() && entry_port != port {
                    return false;
                }
                let name = name.trim_start_matches('*').trim_start_matches('.');
                host == name || host.ends_with(&format!(".{name}"))
            })
    });
    (!excluded).then_some(proxy)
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

    fn ctx_env(pairs: &[(&str, &str)]) -> Ctx {
        let env: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Ctx::with("/tmp".into(), "/tmp/pacer".into(), env, 0.0)
    }

    fn closed_port() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    }

    #[test]
    fn the_proxy_environment_is_honoured_like_fetch() {
        let body = r#"{"models":[{"name":"llama3:8b"}]}"#;
        // A dead proxy: the probe goes through it and finds nothing.
        let host = serve_once("200 OK", body);
        let dead = format!("http://{}", closed_port());
        let url = format!("http://{host}");
        assert_eq!(
            ollama_first_model(&ctx_env(&[("OLLAMA_HOST", &url), ("HTTP_PROXY", &dead)])),
            None
        );
        // NO_PROXY (exact host, then a lower-case variable name) skips it.
        let host = serve_once("200 OK", body);
        let url = format!("http://{host}");
        assert_eq!(
            ollama_first_model(&ctx_env(&[
                ("OLLAMA_HOST", &url),
                ("http_proxy", &dead),
                ("NO_PROXY", "example.org, 127.0.0.1"),
            ])),
            Some("llama3:8b".into())
        );
        // A live proxy answers for a host that does not resolve.
        // The client tunnels with CONNECT; the stand-in grants it and answers the request inside.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            // The request may arrive in pieces.
            let mut n = 0;
            while !buf[..n].ends_with(b"\r\n\r\n") {
                n += stream.read(&mut buf[n..]).unwrap();
            }
            assert!(buf[..n].starts_with(b"CONNECT ollama.invalid:11434"));
            stream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .unwrap();
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let via = format!("http://{proxy}");
        assert_eq!(
            ollama_first_model(&ctx_env(&[
                ("OLLAMA_HOST", "http://ollama.invalid:11434"),
                ("HTTP_PROXY", &via),
            ])),
            Some("llama3:8b".into())
        );
    }

    #[test]
    fn no_proxy_follows_the_usual_list_rules() {
        let url = |s: &str| url::Url::parse(s).unwrap();
        let ctx = |no: &str| ctx_env(&[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", no)]);
        let target = url("http://api.example.com:11434/api/tags");
        assert!(proxy_for(&ctx("example.com"), &target).is_none());
        assert!(proxy_for(&ctx(".example.com"), &target).is_none());
        assert!(proxy_for(&ctx("*"), &target).is_none());
        assert!(proxy_for(&ctx("api.example.com:11434"), &target).is_none());
        assert!(proxy_for(&ctx("api.example.com:80"), &target).is_some());
        assert!(proxy_for(&ctx("ample.com"), &target).is_some());
        assert!(proxy_for(&ctx(""), &target).is_some());
        // An https target needs HTTPS_PROXY.
        assert!(proxy_for(&ctx(""), &url("https://api.example.com/")).is_none());
    }
}
