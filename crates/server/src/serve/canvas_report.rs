//! Authenticated canvas layout upload, with a cap independent of operation bodies.
#![allow(clippy::result_large_err)] // CoreError is the shared operation ABI.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use std::time::Duration;
pub(super) fn matches(path: &str) -> bool {
    path.strip_prefix("/v3/canvas/report/").is_some_and(|id| {
        id.len() == 36
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
    })
}
pub(super) async fn handle(req: Request<Body>, ctx: &Ctx) -> Response {
    if req.method() != axum::http::Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
    }
    let result = upload(req, ctx).await;
    match result {
        Ok(()) => super::native_json(StatusCode::OK, serde_json::json!({"result":{"ok":true}})),
        Err(e) => super::native_error(e),
    }
}
async fn upload(req: Request<Body>, ctx: &Ctx) -> Result<(), CoreError> {
    let id = req
        .uri()
        .path()
        .strip_prefix("/v3/canvas/report/")
        .unwrap_or_default();
    let token = req
        .headers()
        .get("x-pacer-client-worker")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    // Reserve before reading: guessed IDs and another worker never consume a body.
    let lease = pacer_canvas::report::begin_upload(ctx, id, token)?;
    let max = pacer_canvas::report::MAX_BYTES;
    if req
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > max)
    {
        return Err(CoreError::new(Code::TooLarge, "Report exceeds 2 MiB"));
    }
    let bytes = tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(req.into_body(), max),
    )
    .await
    .map_err(|_| CoreError::new(Code::Conflict, "Report upload expired"))?
    .map_err(|_| CoreError::new(Code::TooLarge, "Report exceeds 2 MiB"))?;
    lease.accept(&bytes)
}
