#![allow(clippy::result_large_err)] // CoreError is the established operation boundary.
//! The loopback client a door with no core of its own uses to reach the running service: the
//! `/health` probe and one authenticated `/v3/ops/<op>` call. Only a numeric port is taken, so no
//! caller-controlled host or URL crosses this channel.
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::time::Duration;

type Client = hyper_util::client::legacy::Client<
    hyper_util::client::legacy::connect::HttpConnector,
    axum::body::Body,
>;

fn client() -> Client {
    hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new()).build_http()
}

fn unavailable(what: &str) -> CoreError {
    CoreError::new(
        Code::Unavailable,
        format!("{what} is unavailable in this build"),
    )
}

/// Whether the service on `port` answers `/health` (the CLI's probe: up to three tries when it
/// accepts the connection and is slow, none when the connection is refused).
pub async fn up(port: u16, timeout: Duration) -> bool {
    for _ in 0..3 {
        let Ok(request) = axum::http::Request::builder()
            .uri(format!("http://127.0.0.1:{port}/health"))
            .body(axum::body::Body::empty())
        else {
            return false;
        };
        match tokio::time::timeout(timeout, client().request(request)).await {
            Ok(Ok(response)) => {
                return response.status().as_u16() == 200
                    && response.headers().get("x-pacer").is_some_and(|v| v == "1");
            }
            Ok(Err(_)) => return false,
            Err(_) => {}
        }
    }
    false
}

/// One operation over the service's HTTP door with `token` as the bearer. `instance` names this
/// connection to the door, which uses it for the caller identity of `task.send`. `extra` are more
/// request headers (the planner participant of a message).
pub async fn call(
    port: u16,
    token: &str,
    op: &str,
    params: Value,
    extra: &[(&str, &str)],
) -> Result<Value, CoreError> {
    use http_body_util::BodyExt;
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("http://127.0.0.1:{port}/v3/ops/{op}"))
        .header("authorization", format!("Bearer {token}"))
        .header("origin", format!("http://127.0.0.1:{port}"))
        .header("x-pacer-client", "mcp/stdio")
        .header("content-type", "application/json");
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let request = request
        .body(axum::body::Body::from(params.to_string()))
        .map_err(|_| unavailable("scoped service"))?;
    let response = client()
        .request(request)
        .await
        .map_err(|_| unavailable("scoped service"))?;
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|_| unavailable("scoped service"))?
        .to_bytes();
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        let code = if matches!(status.as_u16(), 401 | 403) {
            Code::NotAllowed
        } else {
            Code::Unavailable
        };
        CoreError::new(
            code,
            format!(
                "pacer serve: HTTP {} {}",
                status.as_u16(),
                String::from_utf8_lossy(&bytes).trim()
            ),
        )
    })?;
    if let Some(error) = value.get("error") {
        return Err(crate::config_sync::error(error));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| unavailable("scoped service"))
}
