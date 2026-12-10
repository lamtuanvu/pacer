//! The two fixed local model servers the connect flow probes (Ollama on 11434,
//! LM Studio on 1234). Both are loopback `http`, so B15 allows them.

use crate::discover::{Discovery, discover_models};
use pacer_foundation::Ctx;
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
