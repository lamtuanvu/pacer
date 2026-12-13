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
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;

    /// A valid one-pixel RGBA PNG (`test/fixtures/live-control/one-pixel.png`).
    const PNG: [u8; 68] = [
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0x0f, 0x04, 0x00, 0x09, 0xfb, 0x03, 0xfd, 0xfb, 0x5e, 0x6b, 0x2b, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx::with(
            dir.into(),
            dir.join("pacer"),
            HashMap::new(),
            1_800_000_000.0,
        )
    }

    fn metadata(at_ms: i64) -> String {
        json!({"method": "window", "scale": 1, "window_id": "1", "pid": 4242,
            "app_version": "t", "app_sha256": "0".repeat(64), "captured_at_ms": at_ms,
            "viewport_width": 1, "viewport_height": 1})
        .to_string()
    }

    fn post(path: &str, worker: &str, meta: &str, body: Vec<u8>) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("x-pacer-capture-worker", worker)
            .header("x-pacer-capture-method", "window")
            .header("x-pacer-capture-scale", "1")
            .header("x-pacer-capture-metadata", meta)
            .body(Body::from(body))
            .unwrap()
    }

    async fn json_of(response: Response) -> (u16, Value) {
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A registered worker with one pending-then-claimed request.
    fn claimed(ctx: &Ctx, name: &str) -> (String, String) {
        let home = ctx.pacer_home.as_path();
        let now = pacer_machine_ops::capture_ops::now_ms(ctx);
        let token = with_broker(home, now, |b| b.register(name)).unwrap();
        let request = with_broker(home, now, |b| b.request(name, "main", "window", None)).unwrap();
        with_broker(home, now, |b| b.claim(name, &token, None)).unwrap();
        (token, request["request_id"].as_str().unwrap().to_owned())
    }

    #[test]
    fn only_a_request_id_shaped_path_matches() {
        let id = "0123456789abcdef0123456789abcdef0123";
        assert_eq!(
            capture_id(&format!("/v3/desktop/capture/{id}/image")),
            Some(id)
        );
        for path in [
            "/v3/desktop/capture/short/image",
            &format!("/v3/desktop/capture/{id}"),
            &format!("/v3/desktop/capture/{id}/image/x"),
            &format!("/v3/desktop/capture/{}/image", id.to_uppercase()),
            &format!("/v2/desktop/capture/{id}/image"),
        ] {
            assert!(!is_capture_path(path), "{path}");
        }
    }

    #[tokio::test]
    async fn a_worker_uploads_and_a_reader_fetches_the_png() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let (token, id) = claimed(&ctx, "up");
        let path = format!("/v3/desktop/capture/{id}/image");
        let at = (ctx.now * 1000.0) as i64;
        // A foreign credential is refused and leaves the request claimed.
        let foreign = post(&path, "wrong", &metadata(at), PNG.to_vec());
        assert_eq!(json_of(handle(foreign, &ctx).await).await.0, 403);
        let ok = post(&path, &token, &metadata(at), PNG.to_vec());
        let (status, body) = json_of(handle(ok, &ctx).await).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["result"]["status"], "complete");
        assert_eq!(body["result"]["metadata"]["width"], 1);
        let get = Request::builder().uri(&path).body(Body::empty()).unwrap();
        let response = handle(get, &ctx).await;
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.to_vec(), PNG.to_vec());
        // A second upload of the same request is a conflict.
        let again = post(&path, &token, &metadata(at), PNG.to_vec());
        assert_eq!(json_of(handle(again, &ctx).await).await.0, 409);
    }

    #[tokio::test]
    async fn bad_uploads_are_refused_and_the_request_stays_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let (token, id) = claimed(&ctx, "bad");
        let path = format!("/v3/desktop/capture/{id}/image");
        let at = (ctx.now * 1000.0) as i64;
        let cases = [
            (
                post(&path, &token, &metadata(at), vec![1, 2, 3]),
                400,
                "Invalid or unsupported capture PNG",
            ),
            (
                post(&path, &token, "{nope", PNG.to_vec()),
                400,
                "Invalid capture metadata header",
            ),
            (
                post(&path, &token, "null", PNG.to_vec()),
                400,
                "Capture metadata header is incomplete or inconsistent",
            ),
            (
                post(
                    &path,
                    &token,
                    &metadata(at).replace("\"scale\":1", "\"scale\":2"),
                    PNG.to_vec(),
                ),
                400,
                "Capture metadata header is incomplete or inconsistent",
            ),
        ];
        for (request, status, message) in cases {
            let (got, body) = json_of(handle(request, &ctx).await).await;
            assert_eq!(
                (got, body["error"]["message"].as_str()),
                (status, Some(message))
            );
        }
        let mut no_method = post(&path, &token, &metadata(at), PNG.to_vec());
        no_method.headers_mut().remove("x-pacer-capture-method");
        let (status, body) = json_of(handle(no_method, &ctx).await).await;
        assert_eq!(
            (status, body["error"]["message"].as_str()),
            (400, Some("Unknown capture method"))
        );
        // An oversize upload is refused up front by its length, and while streaming.
        let big = vec![0u8; CAPTURE_MAX_BYTES + 1];
        let mut declared = post(&path, &token, &metadata(at), Vec::new());
        declared
            .headers_mut()
            .insert("content-length", HeaderValue::from(CAPTURE_MAX_BYTES + 1));
        assert_eq!(json_of(handle(declared, &ctx).await).await.0, 413);
        assert_eq!(
            json_of(handle(post(&path, &token, &metadata(at), big), &ctx).await)
                .await
                .0,
            413
        );
        // None of that used up the claim: a good upload still works.
        let good = post(&path, &token, &metadata(at), PNG.to_vec());
        assert_eq!(json_of(handle(good, &ctx).await).await.0, 200);
    }

    #[tokio::test]
    async fn a_stalled_upload_is_cancelled_and_a_parallel_one_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let (token, id) = claimed(&ctx, "stall");
        let path = format!("/v3/desktop/capture/{id}/image");
        let at = (ctx.now * 1000.0) as i64;
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(2);
        tx.send(Ok(PNG[..8].to_vec())).await.unwrap();
        let stream = Body::from_stream(tokio_stream_from(rx));
        let mut first = post(&path, &token, &metadata(at), Vec::new());
        *first.body_mut() = stream;
        let ctx2 = ctx.clone();
        let task =
            tokio::spawn(
                async move { handle_with(first, &ctx2, Duration::from_millis(150)).await },
            );
        tokio::time::sleep(Duration::from_millis(30)).await;
        let duplicate = post(&path, &token, &metadata(at), PNG.to_vec());
        assert_eq!(json_of(handle(duplicate, &ctx).await).await.0, 409);
        let (status, body) = json_of(task.await.unwrap()).await;
        assert_eq!(
            (status, body["error"]["message"].as_str()),
            (409, Some("Capture upload was cancelled or expired"))
        );
        drop(tx);
        // The reservation was given back.
        let good = post(&path, &token, &metadata(at), PNG.to_vec());
        assert_eq!(json_of(handle(good, &ctx).await).await.0, 200);
    }

    fn tokio_stream_from(
        mut rx: tokio::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
    ) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
        futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
    }

    #[tokio::test]
    async fn other_methods_and_unknown_requests_answer_like_the_typescript_route() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let id = "0123456789abcdef0123456789abcdef0123";
        let path = format!("/v3/desktop/capture/{id}/image");
        let put = Request::builder()
            .method(Method::PUT)
            .uri(&path)
            .body(Body::empty())
            .unwrap();
        assert_eq!(handle(put, &ctx).await.status(), 405);
        let get = Request::builder().uri(&path).body(Body::empty()).unwrap();
        let (status, body) = json_of(handle(get, &ctx).await).await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (404, Some("not_found"))
        );
        // Not complete yet: the image is not ready.
        let (_, id) = claimed(&ctx, "early");
        let get = Request::builder()
            .uri(format!("/v3/desktop/capture/{id}/image"))
            .body(Body::empty())
            .unwrap();
        let (status, body) = json_of(handle(get, &ctx).await).await;
        assert_eq!(
            (status, body["error"]["message"].as_str()),
            (409, Some("Capture image is not ready"))
        );
    }
}
