//! Streaming HTTP forwarding to the current core generation.
use super::auth::AuthKind;
#[cfg(feature = "core")]
use axum::body::to_bytes;
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
#[cfg(feature = "core")]
use http_body_util::BodyExt;
#[cfg(feature = "core")]
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};

/// Marks a response that stands for "the TypeScript core is not reachable". In
/// core-off mode the listener rewrites it into the typed `unavailable` error.
#[derive(Clone, Copy)]
pub struct CoreUnavailable;

/// One pooled client, so requests reuse loopback connections to the core.
#[cfg(feature = "core")]
fn client() -> &'static Client<HttpConnector, Body> {
    static CLIENT: std::sync::OnceLock<Client<HttpConnector, Body>> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| Client::builder(TokioExecutor::new()).build_http())
}
pub fn unavailable(app: bool) -> Response {
    let mut response = if app {
        (
            StatusCode::BAD_GATEWAY,
            axum::response::Html("<!doctype html><p>pacer core is restarting\n</p>"),
        )
            .into_response()
    } else {
        (StatusCode::BAD_GATEWAY, "pacer core is restarting\n").into_response()
    };
    response.extensions_mut().insert(CoreUnavailable);
    response
}
/// Without the `core` feature there is no hop to make.
#[cfg(not(feature = "core"))]
pub async fn forward(_req: Request<Body>, _target: (u16, String), _auth: AuthKind) -> Response {
    unavailable(false)
}
pub fn headers(
    headers: &mut axum::http::HeaderMap,
    token: &str,
    auth: AuthKind,
) -> Result<(), axum::http::header::InvalidHeaderValue> {
    let task_grant = if auth == AuthKind::Task {
        headers.get("authorization").cloned()
    } else {
        None
    };
    headers.remove("authorization");
    headers.remove("cookie");
    headers.remove("x-pacer-work-grant");
    headers.remove("x-pacer-auth");
    headers.insert("authorization", format!("Bearer {token}").parse()?);
    if let Some(grant) = task_grant {
        headers.insert("x-pacer-work-grant", grant);
    }
    headers.insert(
        "x-pacer-auth",
        match auth {
            AuthKind::Bearer => "bearer",
            AuthKind::Cookie => "cookie",
            AuthKind::Task => "task",
            AuthKind::Preview => "preview",
        }
        .parse()?,
    );
    Ok(())
}
#[cfg(feature = "core")]
pub async fn forward(mut req: Request<Body>, target: (u16, String), auth: AuthKind) -> Response {
    let app = req.uri().path().starts_with("/app/");
    let path = req.uri().path();
    if req.method() == "POST" && (path.starts_with("/v2/ops/") || path.starts_with("/v3/ops/")) {
        let (parts, body) = req.into_parts();
        let body = match to_bytes(body, 256 * 1024).await {
            Ok(body) => body,
            // Same status, headers and body as the core's errorResponse.
            Err(_) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    [
                        ("content-type", "application/json;charset=utf-8"),
                        ("x-pacer", "1"),
                    ],
                    r#"{"error":{"code":"too_large","message":"body exceeds 256 KiB"}}"#,
                )
                    .into_response();
            }
        };
        req = Request::from_parts(parts, Body::from(body));
    }
    let uri = format!(
        "http://127.0.0.1:{}{}",
        target.0,
        req.uri().path_and_query().map_or("/", |p| p.as_str())
    );
    let Ok(uri) = uri.parse() else {
        return unavailable(app);
    };
    *req.uri_mut() = uri;
    if let Ok(host) = format!("127.0.0.1:{}", target.0).parse() {
        req.headers_mut().insert("host", host);
    }
    if headers(req.headers_mut(), &target.1, auth).is_err() {
        return unavailable(app);
    }
    match client().request(req).await {
        Ok(response) => {
            let (parts, body) = response.into_parts();
            Response::from_parts(parts, Body::from_stream(body.into_data_stream()))
        }
        Err(_) => unavailable(app),
    }
}

#[cfg(test)]
#[cfg(feature = "core")]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn internal_credentials_replace_all_client_credentials() {
        let mut request = Request::builder()
            .header("authorization", "Bearer public")
            .header("cookie", "pacer_session=private")
            .header("x-pacer-auth", "forged")
            .header("origin", "http://localhost:4317")
            .body(())
            .unwrap();
        headers(request.headers_mut(), "internal", AuthKind::Cookie).unwrap();
        assert_eq!(request.headers()["authorization"], "Bearer internal");
        assert_eq!(request.headers()["x-pacer-auth"], "cookie");
        assert!(!request.headers().contains_key("cookie"));
        assert_eq!(request.headers()["origin"], "http://localhost:4317");
    }
    #[test]
    fn task_grant_is_forwarded_only_in_its_dedicated_header() {
        for prefix in ["pwg", "prg"] {
            let grant = format!("{prefix}_{}", "a".repeat(64));
            let mut request = Request::builder()
                .header("authorization", format!("Bearer {grant}"))
                .header("cookie", "pacer_session=forged")
                .header("x-pacer-auth", "bearer")
                .header("x-pacer-work-grant", "Bearer forged")
                .body(())
                .unwrap();
            headers(request.headers_mut(), "internal", AuthKind::Task).unwrap();
            assert_eq!(request.headers()["authorization"], "Bearer internal");
            assert_eq!(request.headers()["x-pacer-auth"], "task");
            assert_eq!(
                request.headers()["x-pacer-work-grant"],
                format!("Bearer {grant}")
            );
            assert!(!request.headers().contains_key("cookie"));
        }
    }
    #[test]
    fn a_preview_reaches_the_core_with_no_client_credentials() {
        let mut request = Request::builder()
            .header("authorization", "Bearer public")
            .header("cookie", "pacer_session=private")
            .header("x-pacer-work-grant", "Bearer forged")
            .body(())
            .unwrap();
        headers(request.headers_mut(), "internal", AuthKind::Preview).unwrap();
        assert_eq!(request.headers()["authorization"], "Bearer internal");
        assert_eq!(request.headers()["x-pacer-auth"], "preview");
        assert!(!request.headers().contains_key("cookie"));
        assert!(!request.headers().contains_key("x-pacer-work-grant"));
    }
    #[tokio::test]
    async fn oversized_operations_return_core_error_before_connecting() {
        let request = Request::builder()
            .method("POST")
            .uri("/v3/ops/version.get")
            .body(Body::from(vec![0; 300 * 1024]))
            .unwrap();
        let response = forward(request, (1, "secret".into()), AuthKind::Bearer).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(response.headers()["x-pacer"], "1");
        assert_eq!(
            response.headers()["content-type"],
            "application/json;charset=utf-8"
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"error":{"code":"too_large","message":"body exceeds 256 KiB"}})
        );
    }
}
