#![allow(clippy::result_large_err)] // CoreError is the shared operation ABI.
//! Authenticated stored workflow artifacts (`src/serve/artifact-routes.ts`).
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use pacer_foundation::Ctx;
use pacer_workflow_run::artifacts;
use tokio::io::AsyncReadExt;

pub fn ids(path: &str) -> Option<(&str, &str)> {
    let (run, art) = path.strip_prefix("/v3/runs/")?.split_once("/artifacts/")?;
    (artifacts::valid_id(run, "run_") && artifacts::valid_id(art, "art_")).then_some((run, art))
}
fn encode(input: &str) -> String {
    input
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
pub async fn handle(req: Request<Body>, ctx: &Ctx) -> Response {
    if req.method() != Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, "Method not allowed").into_response();
    }
    let Some((run, art)) = ids(req.uri().path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (run, art, ctx) = (run.to_owned(), art.to_owned(), ctx.clone());
    let result = tokio::task::spawn_blocking(move || artifacts::get(&ctx, &run, &art)).await;
    let (meta, file) = match result {
        Ok(Ok(file)) => file,
        Ok(Err(e)) => return super::native_error(e),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mime = meta["mime"].as_str().unwrap_or("application/octet-stream");
    let kind = mime.to_ascii_lowercase();
    let dangerous = kind.starts_with("text/html") || kind.starts_with("image/svg+xml");
    let disposition = if dangerous || kind.starts_with("application/pdf") {
        "attachment"
    } else {
        "inline"
    };
    let length = file.metadata().ok().map(|m| m.len());
    let stream =
        futures_util::stream::try_unfold(tokio::fs::File::from_std(file), |mut file| async move {
            let mut bytes = vec![0u8; 64 * 1024];
            let n = file.read(&mut bytes).await?;
            bytes.truncate(n);
            Ok::<_, std::io::Error>((n != 0).then_some((bytes, file)))
        });
    let mut response = Response::builder();
    if let Some(length) = length {
        response = response.header("Content-Length", length);
    }
    let response = response
        .header("Content-Type", mime)
        .header("X-Content-Type-Options", "nosniff")
        .header(
            "Content-Security-Policy",
            if dangerous {
                "default-src 'none'; sandbox; form-action 'none'; base-uri 'none'"
            } else {
                "default-src 'none'"
            },
        )
        .header("Cache-Control", "no-store")
        .header(
            "Content-Disposition",
            format!(
                "{disposition}; filename*=UTF-8''{}",
                encode(meta["name"].as_str().unwrap_or(""))
            ),
        )
        .body(Body::from_stream(stream));
    response.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
