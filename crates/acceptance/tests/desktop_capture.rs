//! S4.14 scenarios: the desktop capture broker and its image route, answered natively with the
//! core off. The test plays the desktop worker; no screen is captured and no desktop app runs.
//! Recording `screencapture`, `launchctl` and `systemctl` stubs sit first on the sandbox PATH, and
//! every scenario ends by checking that none of them was called.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
};

/// A valid one-pixel RGBA PNG (`test/fixtures/live-control/one-pixel.png`).
const PNG: [u8; 68] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0x0f, 0x04, 0x00,
    0x09, 0xfb, 0x03, 0xfd, 0xfb, 0x5e, 0x6b, 0x2b, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

/// A sandbox whose `screencapture`, `launchctl` and `systemctl` record their calls and do nothing.
fn off() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    let log = sb.scratch("stub-calls").join("calls.log");
    for tool in ["screencapture", "launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
    }
    sb
}

/// The recorded stub calls; the scenario fails when any tool was called.
fn assert_untouched(sb: &Sandbox) {
    let log = sb.scratch("stub-calls").join("calls.log");
    let calls = fs::read_to_string(log).unwrap_or_default();
    assert!(calls.is_empty(), "a stub was called:\n{calls}");
    assert!(!sb.marker_present(), "the TypeScript core was started");
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> (u16, Value) {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    (reply.status, reply.json()["error"].clone())
}

/// A desktop client with its capture worker credential: `(client_id, worker_token)`.
fn desktop(sb: &Sandbox, service: &Service) -> (String, String) {
    let reply = ok(
        sb,
        service,
        "client.register",
        json!({"kind": "desktop", "version": "1", "capture": true}),
    );
    (
        reply["client_id"].as_str().unwrap_or_default().to_owned(),
        reply["capture_worker"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

fn windows() -> Value {
    json!([
        {"label": "main", "window_id": "11", "pid": 4242},
        {"label": "tray", "window_id": "12", "pid": 4242}
    ])
}

fn metadata(window_id: &str, captured_at_ms: u64) -> String {
    json!({"method": "window", "scale": 1, "window_id": window_id, "pid": 4242,
        "app_version": "test", "app_sha256": "0".repeat(64), "captured_at_ms": captured_at_ms,
        "viewport_width": 1, "viewport_height": 1})
    .to_string()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn upload(
    sb: &Sandbox,
    service: &Service,
    request_id: &str,
    worker: &str,
    metadata: &str,
    body: &[u8],
) -> pacer_acceptance::HttpReply {
    sb.http_request(
        service,
        "POST",
        &format!("/v3/desktop/capture/{request_id}/image"),
        &[
            ("X-Pacer-Capture-Worker", worker),
            ("X-Pacer-Capture-Method", "window"),
            ("X-Pacer-Capture-Scale", "1"),
            ("X-Pacer-Capture-Metadata", metadata),
            ("Content-Type", "image/png"),
        ],
        Some(body),
    )
}

/// 1: only a desktop client gets a worker credential, and it is never stored or listed.
#[test]
fn c1_only_a_desktop_client_gets_a_credential_and_it_is_never_stored() {
    let sb = off();
    let service = sb.serve();
    let plain = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "desktop", "version": "1"}),
    );
    assert!(plain.get("capture_worker").is_none(), "{plain}");
    let (status, error) = refused(
        &sb,
        &service,
        "client.register",
        json!({"kind": "app", "version": "1", "capture": true}),
    );
    assert_eq!(
        (status, error["code"].as_str()),
        (400, Some("invalid_input")),
        "{error}"
    );
    assert_eq!(
        error["message"],
        "capture: Only desktop clients can enroll a capture worker"
    );
    let (_, token) = desktop(&sb, &service);
    assert_eq!(token.len(), 64, "{token}");
    let listed = ok(&sb, &service, "client.list", json!({})).to_string();
    let stored =
        fs::read_to_string(sb.pacer_home().join("state").join("clients.json")).unwrap_or_default();
    for text in [listed, stored] {
        assert!(
            !text.contains(&token) && !text.contains("capture_worker"),
            "{text}"
        );
    }
    assert_untouched(&sb);
}

/// 2: a worker with two windows: request, claim, upload and result give a PNG with metadata and a
/// fetchable image; a second claimant gets nothing.
#[test]
fn c2_a_two_window_capture_round_trip() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = desktop(&sb, &service);
    let first = ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token, "windows": windows()}),
    );
    assert_eq!(first, Value::Null);
    let targets = ok(&sb, &service, "desktop.capture.targets", json!({}));
    let labels: Vec<&str> = targets
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["label"].as_str())
        .collect();
    assert_eq!(labels, ["main", "tray"], "{targets}");
    assert_eq!(targets[0]["client_id"], json!(id));
    let request = ok(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": id, "window": "tray"}),
    );
    assert_eq!(
        (request["status"].as_str(), request["mode"].as_str()),
        (Some("pending"), Some("window"))
    );
    let rid = request["request_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // The image is not there before the worker finishes.
    let early = sb.http_raw(&service, "GET", &format!("/v3/desktop/capture/{rid}/image"));
    assert_eq!(early.status, 409, "{}", early.body);
    let claim = ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(
        (claim["request_id"].clone(), claim["status"].clone()),
        (json!(rid), json!("claimed"))
    );
    // A second claimant (the same worker, or any other) gets nothing.
    let again = ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(again, Value::Null);
    let (other_id, other_token) = desktop(&sb, &service);
    let other = ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": other_id, "worker_token": other_token}),
    );
    assert_eq!(other, Value::Null);
    let done = upload(&sb, &service, &rid, &token, &metadata("12", now_ms()), &PNG);
    assert_eq!(done.status, 200, "{}", done.body);
    let result = ok(
        &sb,
        &service,
        "desktop.capture.result",
        json!({"request_id": rid}),
    );
    assert_eq!(result["status"], "complete", "{result}");
    assert_eq!(
        (
            result["metadata"]["width"].clone(),
            result["metadata"]["height"].clone()
        ),
        (json!(1), json!(1)),
        "{result}"
    );
    assert_eq!(result["metadata"]["window_id"], "12");
    let image = sb.http_raw(&service, "GET", &format!("/v3/desktop/capture/{rid}/image"));
    assert_eq!(image.status, 200);
    assert_eq!(image.header("content-type"), Some("image/png"));
    assert_eq!(image.header("cache-control"), Some("no-store"));
    assert_eq!(image.bytes, PNG.to_vec());
    // Unauthenticated callers never see it: the route sits behind the service token.
    let mut anonymous =
        TcpStream::connect(("127.0.0.1", service.port)).unwrap_or_else(|e| panic!("{e}"));
    let head = format!(
        "GET /v3/desktop/capture/{rid}/image HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        service.port
    );
    anonymous
        .write_all(head.as_bytes())
        .unwrap_or_else(|e| panic!("{e}"));
    let mut text = String::new();
    anonymous
        .read_to_string(&mut text)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(text.starts_with("HTTP/1.1 401"), "{text}");
    assert_untouched(&sb);
}

/// 3: oversize, non-PNG, foreign-worker and inconsistent uploads are refused and never use up the claim.
#[test]
fn c3_bad_uploads_are_rejected_and_the_claim_survives() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = desktop(&sb, &service);
    ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token, "windows": windows()}),
    );
    let request = ok(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": id, "window": "main", "mode": "content"}),
    );
    let rid = request["request_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    let meta = metadata("11", now_ms()).replace("\"window\"", "\"content\"");
    let post = |worker: &str, meta: &str, method: &str, body: &[u8]| {
        sb.http_request(
            &service,
            "POST",
            &format!("/v3/desktop/capture/{rid}/image"),
            &[
                ("X-Pacer-Capture-Worker", worker),
                ("X-Pacer-Capture-Method", method),
                ("X-Pacer-Capture-Scale", "1"),
                ("X-Pacer-Capture-Metadata", meta),
            ],
            Some(body),
        )
    };
    let reply = post("0".repeat(64).as_str(), &meta, "content", &PNG);
    assert_eq!(reply.status, 403, "{}", reply.body);
    let reply = post(
        &token,
        &meta,
        "content",
        b"not a png at all, only text bytes.................",
    );
    assert_eq!(
        (reply.status, reply.json()["error"]["message"].clone()),
        (400, json!("Invalid or unsupported capture PNG"))
    );
    let reply = post(&token, &meta, "window", &PNG);
    assert_eq!(
        (reply.status, reply.json()["error"]["message"].clone()),
        (
            400,
            json!("Capture metadata header is incomplete or inconsistent")
        )
    );
    let reply = post(
        &token,
        &metadata("99", now_ms()).replace("\"window\"", "\"content\""),
        "content",
        &PNG,
    );
    assert_eq!(reply.status, 409, "{}", reply.body);
    let reply = post(&token, &meta, "screen", &PNG);
    assert_eq!(
        (reply.status, reply.json()["error"]["message"].clone()),
        (400, json!("Unknown capture method"))
    );
    // An upload that declares more than 16 MiB is refused before its body is read.
    let mut stream =
        TcpStream::connect(("127.0.0.1", service.port)).unwrap_or_else(|e| panic!("{e}"));
    let head = format!(
        "POST /v3/desktop/capture/{rid}/image HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nX-Pacer-Capture-Worker: {token}\r\nX-Pacer-Capture-Method: content\r\nX-Pacer-Capture-Scale: 1\r\nX-Pacer-Capture-Metadata: {meta}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        service.port,
        service.token,
        16 * 1024 * 1024 + 1
    );
    stream
        .write_all(head.as_bytes())
        .unwrap_or_else(|e| panic!("{e}"));
    let mut text = String::new();
    stream
        .read_to_string(&mut text)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(text.starts_with("HTTP/1.1 413"), "{text}");
    assert!(text.contains("Capture exceeds 16 MiB"), "{text}");
    // None of that finished the request: it is still claimed, and a good upload completes it.
    let seen = ok(
        &sb,
        &service,
        "desktop.capture.result",
        json!({"request_id": rid}),
    );
    assert_eq!(seen["status"], "claimed", "{seen}");
    let good = post(&token, &meta, "content", &PNG);
    assert_eq!(good.status, 200, "{}", good.body);
    assert_untouched(&sb);
}

/// 4: the worker reports a failure; only a claimed request takes it, once.
#[test]
fn c4_a_worker_failure_is_recorded_once() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = desktop(&sb, &service);
    let request = ok(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": id, "window": "main"}),
    );
    let rid = request["request_id"].clone();
    // A second request while one is open is busy.
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": id, "window": "tray"}),
    );
    assert_eq!(
        (status, error["message"].as_str()),
        (409, Some("Desktop capture is busy"))
    );
    let fail = json!({"request_id": rid, "worker_token": token, "error": "permission_denied"});
    let (status, _) = refused(&sb, &service, "desktop.capture.complete", fail.clone());
    assert_eq!(status, 409, "not claimed yet");
    ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    let failed = ok(&sb, &service, "desktop.capture.complete", fail.clone());
    assert_eq!(
        (failed["status"].as_str(), failed["error"].as_str()),
        (Some("failed"), Some("permission_denied"))
    );
    let (status, _) = refused(&sb, &service, "desktop.capture.complete", fail);
    assert_eq!(status, 409);
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.complete",
        json!({"request_id": rid, "worker_token": token, "error": "other"}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or_default()
            .starts_with("error: Invalid option"),
        "{error}"
    );
    assert_untouched(&sb);
}

/// 5: a restart drops every pending request and credential with a clear status.
#[test]
fn c5_a_restart_drops_pending_requests() {
    let sb = off();
    let (id, token, rid) = {
        let service = sb.serve();
        let (id, token) = desktop(&sb, &service);
        let request = ok(
            &sb,
            &service,
            "desktop.capture.request",
            json!({"client_id": id, "window": "main"}),
        );
        (
            id,
            token,
            request["request_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let service = sb.serve();
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.result",
        json!({"request_id": rid}),
    );
    assert_eq!(
        (status, error["code"].as_str(), error["message"].as_str()),
        (
            404,
            Some("not_found"),
            Some("Desktop capture expired or does not exist")
        )
    );
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(
        (status, error["code"].as_str()),
        (403, Some("not_allowed")),
        "{error}"
    );
    // The old proof cannot renew either: the worker registers again.
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.register",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(
        (status, error["message"].as_str()),
        (403, Some("Desktop instance renewal proof rejected"))
    );
    let (_, fresh) = desktop(&sb, &service);
    assert_ne!(fresh, token);
    assert_untouched(&sb);
}

/// 6: params are validated with the published Zod-order messages; unknown requests and clients answer as before.
#[test]
fn c6_validation_and_unknown_things() {
    let sb = off();
    let service = sb.serve();
    let (_, error) = refused(&sb, &service, "desktop.capture.request", json!({}));
    assert_eq!(
        error["message"],
        "client_id: Invalid input: expected string, received undefined; window: Invalid option: expected one of \"main\"|\"tray\""
    );
    let (_, error) = refused(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": "c", "worker_token": "xyz"}),
    );
    assert_eq!(
        error["message"],
        "worker_token: Invalid string: must match pattern /^[0-9a-f]{64}$/"
    );
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": "nobody", "window": "main"}),
    );
    assert_eq!(
        (status, error["message"].as_str()),
        (404, Some("Desktop instance is not connected"))
    );
    let (status, _) = refused(
        &sb,
        &service,
        "desktop.capture.result",
        json!({"request_id": "11111111-1111-4111-8111-111111111111"}),
    );
    assert_eq!(status, 404);
    // A non-desktop client is no capture target.
    let app = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "app", "version": "1"}),
    );
    let (status, _) = refused(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": app["client_id"], "window": "main"}),
    );
    assert_eq!(status, 404);
    assert_untouched(&sb);
}

/// 7: the stdio door answers the same operations natively.
#[test]
fn c7_stdio_answers_natively() {
    let sb = off();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let registered = rpc.call(
        "client.register",
        json!({"kind": "desktop", "version": "1", "capture": true}),
    );
    let result = &registered["result"];
    let (id, token) = (
        result["client_id"].clone(),
        result["capture_worker"].clone(),
    );
    assert_eq!(token.as_str().map(str::len), Some(64), "{registered}");
    let request = rpc.call(
        "desktop.capture.request",
        json!({"client_id": id, "window": "main"}),
    );
    let rid = request["result"]["request_id"].clone();
    let claim = rpc.call(
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(claim["result"]["status"], "claimed", "{claim}");
    let failed = rpc.call(
        "desktop.capture.complete",
        json!({"request_id": rid, "worker_token": token, "error": "capture_failed"}),
    );
    assert_eq!(failed["result"]["status"], "failed", "{failed}");
    let seen = rpc.call("desktop.capture.result", json!({"request_id": rid}));
    assert_eq!(seen["result"]["error"], "capture_failed", "{seen}");
    assert_eq!(rpc.finish(), Some(0));
    assert_untouched(&sb);
}

/// 8: wall-clock expiry through the clock seam: a request lasts 60 s; a lapsed worker renews with
/// the proof it was issued, once its client is connected again.
#[cfg(feature = "test-seams")]
#[test]
fn c8_expiry_and_renewal_follow_the_clock() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = desktop(&sb, &service);
    let request = ok(
        &sb,
        &service,
        "desktop.capture.request",
        json!({"client_id": id, "window": "main"}),
    );
    let rid = request["request_id"].clone();
    sb.advance_clock(61.0);
    let (status, _) = refused(
        &sb,
        &service,
        "desktop.capture.result",
        json!({"request_id": rid}),
    );
    assert_eq!(status, 404, "the request expired");
    assert_eq!(
        ok(&sb, &service, "desktop.capture.targets", json!({})),
        json!([])
    );
    // The worker lease (60 s) and the client lease (45 s) both ran out.
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(
        (status, error["code"].as_str()),
        (403, Some("not_allowed")),
        "{error}"
    );
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.register",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(
        (status, error["message"].as_str()),
        (404, Some("Desktop instance is not connected"))
    );
    ok(&sb, &service, "client.heartbeat", json!({"client_id": id}));
    // Another client's proof is no good; its own renews and works again.
    let (other_id, other_token) = desktop(&sb, &service);
    let (status, error) = refused(
        &sb,
        &service,
        "desktop.capture.register",
        json!({"client_id": id, "worker_token": other_token}),
    );
    assert_eq!(
        (status, error["message"].as_str()),
        (403, Some("Desktop instance renewal proof rejected")),
        "{other_id}"
    );
    let renewed = ok(
        &sb,
        &service,
        "desktop.capture.register",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(renewed["worker_token"], json!(token));
    let claim = ok(
        &sb,
        &service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(claim, Value::Null);
    assert_untouched(&sb);
}

/// Starts a claimed capture and returns `(client_id, token, request_id)`.
fn claimed(sb: &Sandbox, service: &Service) -> (String, String, String) {
    let (id, token) = desktop(sb, service);
    ok(
        sb,
        service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token, "windows": windows()}),
    );
    let request = ok(
        sb,
        service,
        "desktop.capture.request",
        json!({"client_id": id, "window": "main"}),
    );
    let rid = request["request_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    ok(
        sb,
        service,
        "desktop.capture.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    (id, token, rid)
}

/// One raw request: returns the reply text up to the end of the connection (write errors are
/// ignored: the service may answer and close before the whole body is sent).
fn raw(port: u16, head: &str, body: &[&[u8]]) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap_or_else(|e| panic!("{e}"));
    stream
        .write_all(head.as_bytes())
        .unwrap_or_else(|e| panic!("{e}"));
    for chunk in body {
        if stream.write_all(chunk).is_err() {
            break;
        }
    }
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    text
}

/// 9: a work or task grant is refused every capture operation and the image route, over stdio and
/// HTTP, never forwarded; a scoped listener refuses them to the service token too.
#[test]
fn c9_scoped_sessions_are_refused_never_forwarded() {
    const OPS: [&str; 6] = [
        "desktop.capture.register",
        "desktop.capture.targets",
        "desktop.capture.request",
        "desktop.capture.claim",
        "desktop.capture.complete",
        "desktop.capture.result",
    ];
    let image = "/v3/desktop/capture/11111111-1111-4111-8111-111111111111/image";
    let mut sb = off();
    // No core reach is permitted for the core-off scoped handshake.
    sb.set_env("PACER_WORK_GRANT", &format!("pwg_{}", "a".repeat(64)));
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(hello["result"]["protocol"], "3.0.0", "{hello}");
    for op in OPS {
        let reply = rpc.call(op, json!({}));
        assert_eq!(
            reply["error"]["data"]["code"], "not_allowed",
            "{op}: {reply}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
    // A scoped listener: the grant as bearer, and the service's own token.
    let service = sb.serve();
    let grant = format!("pwg_{}", "b".repeat(64));
    for op in OPS {
        let head = format!(
            "POST /v3/ops/{op} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {grant}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n",
            service.port
        );
        let text = raw(service.port, &head, &[b"{}"]);
        assert!(text.starts_with("HTTP/1.1 401"), "{op}: {text}");
        assert!(text.contains("not_allowed"), "{op}: {text}");
        let reply = sb.http(&service, op, json!({}));
        assert_eq!(reply.status, 403, "{op}: {}", reply.body);
        assert_eq!(reply.json()["error"]["code"], "not_allowed", "{op}");
    }
    for method in ["GET", "POST"] {
        let head = format!(
            "{method} {image} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {grant}\r\nX-Pacer-Capture-Worker: {}\r\nX-Pacer-Capture-Method: window\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            service.port,
            "0".repeat(64)
        );
        let text = raw(service.port, &head, &[]);
        // Non-operation routes reject a scoped bearer before grant lookup.
        assert!(text.starts_with("HTTP/1.1 403"), "{method}: {text}");
        let reply = sb.http_request(&service, method, image, &[], None);
        assert_eq!(reply.status, 403, "{method}: {}", reply.body);
        assert_eq!(reply.json()["error"]["code"], "not_allowed", "{method}");
    }
    assert_untouched(&sb);
}

/// 10: a chunked body past 16 MiB (no declared length) is refused 413 while streaming and the claim survives.
#[test]
fn c10_a_chunked_body_past_the_limit_is_refused_and_the_claim_survives() {
    let sb = off();
    let service = sb.serve();
    let (_, token, rid) = claimed(&sb, &service);
    let meta = metadata("11", now_ms());
    let head = format!(
        "POST /v3/desktop/capture/{rid}/image HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nX-Pacer-Capture-Worker: {token}\r\nX-Pacer-Capture-Method: window\r\nX-Pacer-Capture-Scale: 1\r\nX-Pacer-Capture-Metadata: {meta}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        service.port, service.token
    );
    let mib = vec![0u8; 1024 * 1024];
    let size_line = format!("{:x}\r\n", mib.len());
    let mut pieces: Vec<&[u8]> = Vec::new();
    for _ in 0..17 {
        pieces.push(size_line.as_bytes());
        pieces.push(&mib);
        pieces.push(b"\r\n");
    }
    pieces.push(b"0\r\n\r\n");
    let text = raw(service.port, &head, &pieces);
    assert!(
        text.starts_with("HTTP/1.1 413"),
        "{}",
        &text[..text.len().min(300)]
    );
    assert!(
        text.contains("Capture exceeds 16 MiB"),
        "{}",
        &text[..text.len().min(300)]
    );
    let seen = ok(
        &sb,
        &service,
        "desktop.capture.result",
        json!({"request_id": rid}),
    );
    assert_eq!(seen["status"], "claimed", "{seen}");
    let good = upload(&sb, &service, &rid, &token, &meta, &PNG);
    assert_eq!(good.status, 200, "{}", good.body);
    assert_untouched(&sb);
}

/// 11: a client that aborts mid-upload gives the reservation back; a retry then succeeds.
#[test]
fn c11_an_aborted_upload_is_released_and_the_retry_succeeds() {
    let sb = off();
    let service = sb.serve();
    let (_, token, rid) = claimed(&sb, &service);
    let meta = metadata("11", now_ms());
    let head = format!(
        "POST /v3/desktop/capture/{rid}/image HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nX-Pacer-Capture-Worker: {token}\r\nX-Pacer-Capture-Method: window\r\nX-Pacer-Capture-Scale: 1\r\nX-Pacer-Capture-Metadata: {meta}\r\nContent-Length: {}\r\n\r\n",
        service.port,
        service.token,
        PNG.len()
    );
    {
        let mut stream =
            TcpStream::connect(("127.0.0.1", service.port)).unwrap_or_else(|e| panic!("{e}"));
        stream
            .write_all(head.as_bytes())
            .unwrap_or_else(|e| panic!("{e}"));
        stream
            .write_all(&PNG[..8])
            .unwrap_or_else(|e| panic!("{e}"));
        // The reservation is taken before the body is read.
        assert!(
            sb.wait_until(std::time::Duration::from_secs(10), || {
                sb.http(
                    &service,
                    "desktop.capture.result",
                    json!({"request_id": rid}),
                )
                .json()["result"]["status"]
                    == "uploading"
            }),
            "the upload never reserved the request"
        );
        // A parallel upload meanwhile is a conflict.
        let parallel = upload(&sb, &service, &rid, &token, &meta, &PNG);
        assert_eq!(parallel.status, 409, "{}", parallel.body);
    }
    // The stream is dropped: the service gives the claim back.
    assert!(
        sb.wait_until(std::time::Duration::from_secs(20), || {
            sb.http(
                &service,
                "desktop.capture.result",
                json!({"request_id": rid}),
            )
            .json()["result"]["status"]
                == "claimed"
        }),
        "the aborted upload was never released"
    );
    let retry = upload(&sb, &service, &rid, &token, &meta, &PNG);
    assert_eq!(retry.status, 200, "{}", retry.body);
    let image = sb.http_raw(&service, "GET", &format!("/v3/desktop/capture/{rid}/image"));
    assert_eq!(image.bytes, PNG.to_vec());
    assert_untouched(&sb);
}
