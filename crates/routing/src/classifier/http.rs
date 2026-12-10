use super::MAX_RESPONSE_BYTES;
use serde_json::Value;
use std::time::Duration;

/// An http(s) URL without user info.
pub(crate) fn valid_base_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
}

/// `localhost`, `127.0.0.1`, `[::1]` and `*.localhost`: an answer from there stays on the machine.
pub(crate) fn is_local_url(url: &str) -> bool {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if let Some(end) = authority.strip_prefix('[').and_then(|a| a.find(']')) {
        &authority[..end + 2]
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let host = host.to_ascii_lowercase();
    host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host.ends_with(".localhost")
}

pub(crate) fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// POSTs `body` as JSON and returns the parsed reply. No redirect is followed and no proxy is
/// used, so a bearer key goes only to the configured origin. Errors are short and never hold
/// the key, a header or a body.
pub(crate) fn post_json(
    url: &str,
    body: &Value,
    timeout: Duration,
    bearer: Option<&str>,
) -> Result<Value, String> {
    let agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(timeout))
        .build()
        .new_agent();
    let mut request = agent.post(url).header("content-type", "application/json");
    if let Some(key) = bearer {
        request = request.header("authorization", &format!("Bearer {key}"));
    }
    let payload = serde_json::to_vec(body).map_err(|_| "request is not serializable".to_owned())?;
    let mut response = request.send(&payload[..]).map_err(|e| match e {
        ureq::Error::Timeout(_) => "request timed out".to_owned(),
        ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            "connection refused".to_owned()
        }
        _ => "request failed".to_owned(),
    })?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(|_| "response is unreadable or too large".to_owned())?;
    serde_json::from_str(&text).map_err(|_| "response is not JSON".to_owned())
}
