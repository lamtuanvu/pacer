//! The one outbound HTTP door of the endpoint crate (SEC-2, B15).
//!
//! Every request is a bounded GET: a hard deadline, a response size cap, no
//! redirects (a redirect would carry the key to another host), no proxy from the
//! environment, and TLS (rustls) for `https`. A key travels only in the
//! `Authorization` header of the one request it was given for. Errors are fixed
//! kinds; no URL, header or transport text reaches a caller.

use crate::secret::Secret;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

/// A response body over this size is refused.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// What a GET produced.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Why a GET produced nothing. Fixed kinds only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetFailure {
    Timeout,
    Unreachable,
    TooLarge,
}

/// The transport seam: production uses [`UreqTransport`]; a test may count calls.
pub trait Transport: Send + Sync {
    fn get(
        &self,
        url: &str,
        bearer: Option<&Secret>,
        timeout: Duration,
        max_body: usize,
    ) -> Result<Response, NetFailure>;
}

/// Blocking HTTP over `ureq` with rustls. Call it from `spawn_blocking`.
pub struct UreqTransport;

impl Transport for UreqTransport {
    fn get(
        &self,
        url: &str,
        bearer: Option<&Secret>,
        timeout: Duration,
        max_body: usize,
    ) -> Result<Response, NetFailure> {
        get_via(None, url, bearer, timeout, max_body)
    }
}

/// A transport that goes through the given proxy URL (`None` goes direct). Used where the
/// reference's `fetch` honours the proxy environment.
pub struct ProxiedTransport(pub Option<String>);

impl Transport for ProxiedTransport {
    fn get(
        &self,
        url: &str,
        bearer: Option<&Secret>,
        timeout: Duration,
        max_body: usize,
    ) -> Result<Response, NetFailure> {
        let proxy = match &self.0 {
            Some(p) => Some(ureq::Proxy::new(p).map_err(|_| NetFailure::Unreachable)?),
            None => None,
        };
        get_via(proxy, url, bearer, timeout, max_body)
    }
}

fn get_via(
    proxy: Option<ureq::Proxy>,
    url: &str,
    bearer: Option<&Secret>,
    timeout: Duration,
    max_body: usize,
) -> Result<Response, NetFailure> {
    {
        let agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(proxy)
            .timeout_global(Some(timeout))
            .build()
            .new_agent();
        let mut request = agent.get(url);
        if let Some(key) = bearer.filter(|k| !k.is_empty()) {
            request = request.header("authorization", format!("Bearer {}", key.expose()));
        }
        let mut response = request.call().map_err(|e| match e {
            ureq::Error::Timeout(_) => NetFailure::Timeout,
            _ => NetFailure::Unreachable,
        })?;
        let status = response.status().as_u16();
        let declared = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if declared.is_some_and(|n| n > max_body as u64) {
            return Err(NetFailure::TooLarge);
        }
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(max_body as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::TimedOut {
                    NetFailure::Timeout
                } else {
                    NetFailure::Unreachable
                }
            })?;
        if body.len() > max_body {
            return Err(NetFailure::TooLarge);
        }
        Ok(Response { status, body })
    }
}

fn private_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

fn private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return private_v4(v4);
    }
    let first = ip.segments()[0];
    ip.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
}

/// B15: plain `http` is allowed only for loopback and private-range hosts,
/// written as an address or as `localhost`. A hostname cannot be classified
/// without resolving it (and a resolved name can change), so any other host
/// needs `https`.
#[must_use]
pub fn plain_http_allowed(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(ip) => private_v4(*ip),
        url::Host::Ipv6(ip) => private_v6(*ip),
        url::Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
    }
}
