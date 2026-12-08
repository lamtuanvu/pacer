#![allow(clippy::result_large_err)]
//! Rust client for `/_internal/loop-effects`, the private route through which
//! service loops ask TypeScript Core for the steps that still need its plugin
//! grants and one-use authorities (B1.1). Every kind names the slice that
//! deletes it in `docs/testing/m2-ledger.md`.

use pacer_foundation::api::CoreError;
use serde_json::{Value, json};

/// The core child's current internal port and fresh bearer token.
pub type CoreTarget = (u16, String);

fn unavailable(message: &str) -> CoreError {
    CoreError::new(pacer_foundation::api::Code::Unavailable, message)
}

fn map_body(value: &Value) -> Result<Value, CoreError> {
    if let Some(error) = value.get("error") {
        return Err(crate::config_sync::error(error));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| unavailable("invalid loop-effects response"))
}

/// POST one loop effect to the core child. Like the other bridges this is
/// bearer-only and has no caller deadline: the service owns the loop cadence.
pub async fn http(target: Option<CoreTarget>, request: &Value) -> Result<Value, CoreError> {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use hyper_util::{
        client::legacy::{Client, connect::HttpConnector},
        rt::TokioExecutor,
    };
    let run = async {
        let (port, token) = target.ok_or_else(|| unavailable("pacer core is restarting"))?;
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("http://127.0.0.1:{port}/_internal/loop-effects"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "request": request }).to_string()))
            .map_err(|_| unavailable("loop-effects bridge unavailable"))?;
        let client: Client<HttpConnector, Body> =
            Client::builder(TokioExecutor::new()).build_http();
        let response = client
            .request(req)
            .await
            .map_err(|_| unavailable("loop-effects bridge unavailable"))?;
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|_| unavailable("invalid loop-effects response"))?
            .to_bytes();
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| unavailable("invalid loop-effects response"))?;
        map_body(&value)
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), run)
        .await
        .map_err(|_| unavailable("loop-effects bridge timed out"))?
}
