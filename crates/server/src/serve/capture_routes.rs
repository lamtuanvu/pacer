#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

//! Native `/v3/desktop/capture/<request id>/image`, ported from `src/serve/desktop-capture.ts`.
//!
//! The caller has already checked Host and bearer/cookie/Origin auth. A worker uploads the PNG with
//! its credential in `X-Pacer-Capture-Worker`; the body is bounded to 16 MiB while it is read and the
//! upload must finish inside the broker's deadline. A reader fetches the finished image with plain
//! service authentication.
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use pacer_desktop_capture::{CAPTURE_MAX_BYTES, metadata::Metadata, with_broker};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const UPLOAD_LIMIT: Duration = Duration::from_secs(10);

/// `^/v3/desktop/capture/([0-9a-f-]{36})/image$`: the request id in the path, if it matches.
pub fn capture_id(path: &str) -> Option<&str> {
    let id = path
        .strip_prefix("/v3/desktop/capture/")?
        .strip_suffix("/image")?;
    (id.len() == 36
        && id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-')))
    .then_some(id)
}

pub fn is_capture_path(path: &str) -> bool {
    capture_id(path).is_some()
}

fn json_response(status: StatusCode, body: Value) -> Response {
    let mut response = (status, axum::Json(body)).into_response();
    response.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/json;charset=utf-8"),
    );
    response
}

fn failure(error: &CoreError) -> Response {
    json_response(
        StatusCode::from_u16(error.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        error.body(),
    )
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

/// `Number(header)`: a missing or blank header is `0`, text that is no number is `NaN`.
fn number(text: Option<&str>) -> f64 {
    match text.map(str::trim) {
        None | Some("") => 0.0,
        Some(text) => text.parse::<f64>().unwrap_or(f64::NAN),
    }
}

fn now_ms(ctx: &Ctx) -> i64 {
    pacer_machine_ops::capture_ops::now_ms(ctx)
}

/// Handles the image route with the production upload limit.
pub async fn handle(req: Request<Body>, ctx: &Ctx) -> Response {
    handle_with(req, ctx, UPLOAD_LIMIT).await
}

/// Handles the image route; `limit` caps how long an upload may take (the broker's own deadline
/// still applies).
pub async fn handle_with(req: Request<Body>, ctx: &Ctx, limit: Duration) -> Response {
    let Some(id) = capture_id(req.uri().path()).map(str::to_owned) else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    match *req.method() {
        Method::GET => match with_broker(&ctx.pacer_home, now_ms(ctx), |b| b.image(&id)) {
            Ok(bytes) => {
                let mut response = Response::new(Body::from(bytes));
                let headers = response.headers_mut();
                headers.insert("content-type", HeaderValue::from_static("image/png"));
                headers.insert("cache-control", HeaderValue::from_static("no-store"));
                response
            }
            Err(error) => failure(&error),
        },
        Method::POST => upload(req, ctx, &id, limit).await,
        _ => (StatusCode::METHOD_NOT_ALLOWED, "Method not allowed").into_response(),
    }
}

async fn upload(req: Request<Body>, ctx: &Ctx, id: &str, limit: Duration) -> Response {
    let (parts, body) = req.into_parts();
    let worker = header_text(&parts.headers, "x-pacer-capture-worker").unwrap_or_default();
    let scale = number(header_text(&parts.headers, "x-pacer-capture-scale").as_deref());
    let method = header_text(&parts.headers, "x-pacer-capture-method");
    if !matches!(method.as_deref(), Some("window" | "content")) {
        return failure(&CoreError::new(
            Code::InvalidInput,
            "Unknown capture method",
        ));
    }
    let home = ctx.pacer_home.as_path();
    let started = Instant::now();
    let begin = now_ms(ctx);
    // Reserve before reading: duplicate readers cannot each allocate another 16 MiB.
    let reservation = match with_broker(home, begin, |b| b.begin_upload(id, &worker)) {
        Ok(reservation) => reservation,
        Err(error) => return failure(&error),
    };
    let outcome = read_and_complete(
        parts.headers,
        body,
        (ctx, id, &worker),
        (&method.unwrap_or_default(), scale),
        (&reservation, begin, started, limit),
    )
    .await;
    // Whatever happened, a reservation that did not end in a result goes back to the claim.
    let finish = now_ms(ctx).max(begin) + i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let _ = with_broker(home, finish, |b| {
        b.release_upload(id, &reservation.nonce);
        Ok(())
    });
    match outcome {
        Ok(result) => json_response(StatusCode::OK, json!({"result": result})),
        Err(error) => failure(&error),
    }
}

async fn read_and_complete(
    headers: HeaderMap,
    mut body: Body,
    (ctx, id, worker): (&Ctx, &str, &str),
    (method, scale): (&str, f64),
    (reservation, begin, started, limit): (&pacer_desktop_capture::Upload, i64, Instant, Duration),
) -> Result<Value, CoreError> {
    let too_large = || CoreError::new(Code::TooLarge, "Capture exceeds 16 MiB");
    if header_text(&headers, "content-length")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .is_some_and(|n| n > CAPTURE_MAX_BYTES as f64)
    {
        return Err(too_large());
    }
    let remaining = u64::try_from((reservation.deadline_ms - begin).max(1)).unwrap_or(1);
    let window = Duration::from_millis(remaining).min(limit);
    let cancelled = || CoreError::new(Code::Conflict, "Capture upload was cancelled or expired");
    let mut bytes: Vec<u8> = Vec::new();
    let read = async {
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| cancelled())?;
            if let Some(chunk) = frame.data_ref() {
                if bytes.len() + chunk.len() > CAPTURE_MAX_BYTES {
                    return Err(too_large());
                }
                bytes.extend_from_slice(chunk);
            }
        }
        Ok(())
    };
    match tokio::time::timeout(window, read).await {
        Ok(result) => result?,
        Err(_) => return Err(cancelled()),
    }
    if i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX) + begin
        >= reservation.deadline_ms
    {
        return Err(CoreError::new(Code::Conflict, "Capture upload expired"));
    }
    let raw: Value = serde_json::from_str(
        &header_text(&headers, "x-pacer-capture-metadata").unwrap_or_else(|| "null".to_owned()),
    )
    .map_err(|_| CoreError::new(Code::InvalidInput, "Invalid capture metadata header"))?;
    let consistent = Metadata::parse(&raw)
        .is_some_and(|parsed| parsed.method == method && parsed.scale == scale);
    if !consistent {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Capture metadata header is incomplete or inconsistent",
        ));
    }
    let at = || begin + i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let nonce = Some(reservation.nonce.as_str());
    // The checks that precede the image come first (and under the lock); the PNG itself is
    // validated on a blocking thread, outside the broker lock.
    with_broker(&ctx.pacer_home, at(), |b| {
        b.precheck(id, worker, bytes.len(), nonce).map(|_| ())
    })?;
    let bytes = Arc::new(bytes);
    let checked = Arc::clone(&bytes);
    let dims =
        tokio::task::spawn_blocking(move || pacer_desktop_capture::png::validate_png(&checked))
            .await
            .map_err(|_| CoreError::new(Code::Internal, "PNG validation did not finish"))??;
    with_broker(&ctx.pacer_home, at(), |b| {
        b.complete_validated(id, worker, &bytes, dims, &raw, nonce)
    })
}

#[cfg(test)]
#[path = "tests/capture_routes.rs"]
mod tests;
