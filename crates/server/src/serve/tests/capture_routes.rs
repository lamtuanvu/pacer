#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

/// A valid one-pixel RGBA PNG (`test/fixtures/live-control/one-pixel.png`).
const PNG: [u8; 68] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0x0f, 0x04, 0x00,
    0x09, 0xfb, 0x03, 0xfd, 0xfb, 0x5e, 0x6b, 0x2b, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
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
        tokio::spawn(async move { handle_with(first, &ctx2, Duration::from_millis(150)).await });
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
