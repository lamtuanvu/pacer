#![allow(clippy::unwrap_used)]

use axum::{
    body::to_bytes,
    http::{Request, StatusCode},
};
use pacer_foundation::Ctx;
use pacer_server::serve::{
    app_assets, app_codes, app_pages,
    auth::{self, AuthKind, Decision},
    sessions,
};

#[tokio::test]
async fn embedded_app_route_parity() {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("../../../test/fixtures/app-route-parity.json")).unwrap();
    let assets: Vec<Value> =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/app-assets.json"))).unwrap();
    for row in rows {
        let path = row["path"].as_str().unwrap();
        let method = row["method"].as_str().unwrap();
        let file = assets.iter().find(|asset| asset["path"] == row["asset"]);
        let tag = file
            .filter(|file| file["path"] != "index.html")
            .map(|file| {
                format!(
                    "\"{}\"",
                    &hex::encode(Sha256::digest(file["text"].as_str().unwrap().as_bytes()))[..32]
                )
            });
        let mut builder = Request::builder().method(method).uri(path);
        if row["conditional"] == true {
            builder = builder.header("if-none-match", tag.as_ref().unwrap());
        }
        if row["repeatedConditional"] == true {
            builder = builder
                .header("if-none-match", tag.as_ref().unwrap())
                .header("if-none-match", "\"other\"");
        }
        let req = builder.body(()).unwrap();
        let response = app_assets::route(&req);
        if row["forward"] == true {
            if path == "/app/auth" {
                // The sign-in hop is redeemed in serve::handle, not app_assets::route.
                assert!(response.is_none(), "{method} {path}");
            } else if path.starts_with("/app/") {
                // Asset misses and unsupported methods now render the native page.
                let (message, status) = if method == "POST" {
                    ("Method not allowed.", StatusCode::METHOD_NOT_ALLOWED)
                } else {
                    ("Not found.", StatusCode::NOT_FOUND)
                };
                let response = response.unwrap_or_else(|| panic!("{method} {path}"));
                let expected = app_pages::app_page(message, status);
                assert_eq!(response.status(), expected.status(), "{method} {path}");
                for (name, value) in expected.headers() {
                    assert_eq!(
                        response.headers().get(name),
                        Some(value),
                        "{method} {path}: {name}"
                    );
                }
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                let expected = to_bytes(expected.into_body(), usize::MAX).await.unwrap();
                assert_eq!(body, expected, "{method} {path}");
            } else {
                assert!(response.is_none(), "{method} {path}");
            }
            continue;
        }
        let response = response.unwrap();
        assert_eq!(
            response.status().as_u16(),
            if row["conditional"] == true { 304 } else { 200 },
            "{path}"
        );
        let file = file.unwrap();
        for (header, expected) in [
            ("content-type", file["type"].as_str().unwrap()),
            ("cache-control", row["cache"].as_str().unwrap()),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
        ] {
            assert_eq!(
                response.headers().get(header).unwrap(),
                expected,
                "{path}: {header}"
            );
        }
        assert_eq!(
            response.headers().get("etag").map(|v| v.to_str().unwrap()),
            tag.as_deref(),
            "{path}"
        );
        let csp = response
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(csp.contains("default-src 'self'"), "{path}");
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        if method == "HEAD" || row["conditional"] == true {
            assert!(body.is_empty(), "{path}");
        } else if file["path"] == "index.html" {
            let nonce = csp
                .split("'nonce-")
                .nth(1)
                .unwrap()
                .split('\'')
                .next()
                .unwrap();
            assert_eq!(
                body.as_ref(),
                file["text"]
                    .as_str()
                    .unwrap()
                    .replace(
                        "</head>",
                        &format!("<meta name=\"pacer-style-nonce\" content=\"{nonce}\"></head>")
                    )
                    .as_bytes(),
                "{path}"
            );
        } else {
            assert_eq!(
                body.as_ref(),
                file["text"].as_str().unwrap().as_bytes(),
                "{path}"
            );
        }
    }
}
use serde_json::Value;
use sha2::{Digest, Sha256};

#[test]
fn embedded_assets_match_the_tracked_manifest() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("app/assets.generated.json")).unwrap(),
    )
    .unwrap();
    let embedded: Value =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/app-assets.json"))).unwrap();
    assert_eq!(
        manifest["files"], embedded,
        "embedded assets differ from app/assets.generated.json"
    );
}

fn fixture() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    (dir, ctx)
}

#[test]
fn rejection_content_types_match_the_bun_public_listener() {
    let (_dir, ctx) = fixture();
    for (host, status, content_type) in [
        ("127.0.0.1:4317", 401, Some("text/plain;charset=utf-8")),
        ("foreign.invalid", 421, None),
    ] {
        let req = Request::builder()
            .uri("/v3/hello")
            .header("host", host)
            .body(())
            .unwrap();
        let Decision::Reject(response) = auth::classify(&req, 4317, "token", &ctx) else {
            panic!("request must be rejected");
        };
        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .map(|v| v.to_str().unwrap()),
            content_type
        );
    }
}

#[test]
fn enforcement_identity_reaches_only_denial_step_self_and_participant_reads() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let identity = format!("pet_{}", "a".repeat(64));
    for (method, path, forwarded) in [
        ("POST", "/v3/ops/dispatch.enforcement.denied", true),
        ("POST", "/v3/ops/dispatch.child", false),
        // The caller gate verifies the task and attempt before these scoped operations.
        ("POST", "/v3/ops/step.result", true),
        ("POST", "/v3/ops/step.artifact", true),
        ("POST", "/v3/ops/question.ask", true),
        ("POST", "/v3/ops/run.get", true),
        ("GET", "/v3/ops/dispatch.enforcement.denied", false),
        ("GET", "/v3/snapshot", false),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:4317")
            .header("authorization", format!("Bearer {identity}"))
            .body(())
            .unwrap();
        match auth::classify(&req, 4317, &token, &ctx) {
            Decision::Forward {
                auth: AuthKind::Task,
            } if forwarded => {}
            Decision::Reject(response) if !forwarded => assert_eq!(response.status().as_u16(), 403),
            _ => panic!("unexpected enforcement identity route: {method} {path}"),
        }
    }
}

#[tokio::test]
async fn committed_auth_goldens() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let cookie = format!("pacer_session={}", sessions::create(&ctx).unwrap());
    let rows: Vec<Value> = serde_json::from_str(include_str!("golden/serve-auth.json")).unwrap();
    for row in rows {
        let path = row["path"].as_str().unwrap();
        let name = row["name"].as_str().unwrap();
        let mut req = Request::builder()
            .method(row["method"].as_str().unwrap())
            .uri(path);
        for (key, value) in row["headers"].as_object().unwrap() {
            req = req.header(
                key,
                value
                    .as_str()
                    .unwrap()
                    .replace("<port>", "4317")
                    .replace("<token>", &token)
                    .replace("<cookie>", &cookie),
            );
        }
        match auth::classify(&req.body(()).unwrap(), 4317, &token, &ctx) {
            Decision::Health => assert_eq!(path, "/health", "{name}"),
            Decision::AppAuth => {
                assert_eq!(path, "/app/auth", "{name}");
                // No code was supplied, so the native hop is the expired-link page.
                assert!(!app_codes::redeem(&ctx, "").unwrap(), "{name}");
                let page = app_pages::app_page(
                    "This link has expired. Run `pacer open` again.",
                    StatusCode::FORBIDDEN,
                );
                assert_eq!(
                    page.status().as_u16() as u64,
                    row["status"].as_u64().unwrap(),
                    "{name}"
                );
                let body = to_bytes(page.into_body(), usize::MAX).await.unwrap();
                assert_eq!(
                    hex::encode(Sha256::digest(&body)),
                    row["bodySha256"].as_str().unwrap(),
                    "{name}"
                );
            }
            Decision::Forward { auth } => {
                assert_eq!(row["status"], 200, "{name}");
                assert_eq!(
                    auth,
                    if name.starts_with("cookie") {
                        AuthKind::Cookie
                    } else {
                        AuthKind::Bearer
                    }
                );
            }
            Decision::Reject(response) => {
                assert_eq!(
                    response.status().as_u16() as u64,
                    row["status"].as_u64().unwrap(),
                    "{name}"
                );
                // App rejections now render natively: compare the page bytes to the golden.
                if let Some(page) = response.extensions().get::<auth::AppPage>().cloned() {
                    assert!(path.starts_with("/app/"));
                    let page = app_pages::app_page(page.message, page.status);
                    assert_eq!(
                        page.status().as_u16() as u64,
                        row["status"].as_u64().unwrap(),
                        "{name}"
                    );
                    let body = to_bytes(page.into_body(), usize::MAX).await.unwrap();
                    assert_eq!(
                        hex::encode(Sha256::digest(&body)),
                        row["bodySha256"].as_str().unwrap(),
                        "{name}"
                    );
                    continue;
                }
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                if let Some(hash) = row["bodySha256"].as_str() {
                    assert_eq!(hex::encode(Sha256::digest(&body)), hash, "{name}");
                } else {
                    assert_eq!(
                        std::str::from_utf8(&body).unwrap(),
                        row["body"].as_str().unwrap(),
                        "{name}"
                    );
                }
            }
        }
    }
}

#[test]
fn sessions_slide_only_after_a_day_and_expire() {
    let (_dir, mut ctx) = fixture();
    let value = sessions::create(&ctx).unwrap();
    let path = ctx.pacer_home.join("app/sessions.json");
    let original = std::fs::read(&path).unwrap();
    ctx.now += 86400.0;
    assert!(sessions::check(&ctx, &value).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    ctx.now += 1.0;
    assert!(sessions::check(&ctx, &value).unwrap());
    assert_ne!(std::fs::read(&path).unwrap(), original);
    assert!(!sessions::check(&ctx, "wrong").unwrap());
    ctx.now += sessions::SESSION_SECONDS;
    assert!(!sessions::check(&ctx, &value).unwrap());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[test]
fn token_reuse_and_safe_comparison() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    assert_eq!(token.len(), 48);
    assert_eq!(auth::ensure_token(&ctx).unwrap(), token);
    std::fs::write(ctx.pacer_home.join("token"), "  existing-token\n").unwrap();
    assert_eq!(auth::ensure_token(&ctx).unwrap(), "existing-token");
    assert!(auth::safe_equal("secret", "secret"));
    assert!(!auth::safe_equal("secret", "secreu"));
    assert!(!auth::safe_equal("secret", "secrets"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(ctx.pacer_home.join("token"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn concurrent_token_initialization_publishes_one_token() {
    for empty in [false, true] {
        let (_dir, ctx) = fixture();
        std::fs::create_dir_all(&ctx.pacer_home).unwrap();
        if empty {
            std::fs::write(ctx.pacer_home.join("token"), "").unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let tokens = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..16)
                .map(|_| {
                    let barrier = barrier.clone();
                    let ctx = &ctx;
                    scope.spawn(move || {
                        barrier.wait();
                        auth::ensure_token(ctx).unwrap()
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(tokens.iter().all(|token| token == &tokens[0]));
        assert_eq!(
            std::fs::read_to_string(ctx.pacer_home.join("token"))
                .unwrap()
                .trim(),
            tokens[0]
        );
    }
}

#[test]
fn token_and_cookie_trim_match_javascript() {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("../../../test/fixtures/js-trim-parity.json")).unwrap();
    for row in rows {
        assert_eq!(
            auth::js_trim(row["value"].as_str().unwrap()),
            row["expected"].as_str().unwrap()
        );
    }
    let (_dir, ctx) = fixture();
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(
        ctx.pacer_home.join("token"),
        "\u{FEFF}existing-token\u{2028}",
    )
    .unwrap();
    assert_eq!(auth::ensure_token(&ctx).unwrap(), "existing-token");
}

#[test]
fn token_replacement_is_atomic_and_private() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (_dir, ctx) = fixture();
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    let path = ctx.pacer_home.join("token");
    std::fs::write(&path, "").unwrap();
    let original_inode = std::fs::metadata(&path).unwrap().ino();
    let token = auth::ensure_token(&ctx).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{token}\n")
    );
    assert_ne!(std::fs::metadata(&path).unwrap().ino(), original_inode);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&ctx.pacer_home)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let mut names: Vec<_> = std::fs::read_dir(&ctx.pacer_home)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, [".token.lock", "token"]);
    assert_eq!(
        std::fs::metadata(ctx.pacer_home.join(".token.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

/// A terminal's session (`terminal: true`, made by the core for one call) is short and never slid to a month when a cookie checks it.
#[test]
fn a_terminal_session_is_never_slid_to_a_month() {
    use sha2::{Digest, Sha256};
    let (_dir, mut ctx) = fixture();
    let value = "ab".repeat(32);
    let path = ctx.pacer_home.join("app/sessions.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = serde_json::json!([{"hash": hex::encode(Sha256::digest(value.as_bytes())), "expiresAt": ctx.now + 120.0, "terminal": true}]);
    std::fs::write(&path, record.to_string()).unwrap();
    ctx.now += 100.0;
    assert!(sessions::check(&ctx, &value).unwrap());
    let kept: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        kept[0]["expiresAt"],
        serde_json::json!(ctx.now - 100.0 + 120.0)
    );
    ctx.now += 21.0;
    assert!(!sessions::check(&ctx, &value).unwrap());
}

#[test]
fn invalid_session_records_and_io_errors() {
    let (_dir, ctx) = fixture();
    assert!(!sessions::check(&ctx, "missing").unwrap());
    let value = sessions::create(&ctx).unwrap();
    let path = ctx.pacer_home.join("app/sessions.json");
    for data in [
        "{",
        "{}",
        "[null,{}, {\"hash\":\"bad\",\"expiresAt\":9999999999}]",
    ] {
        std::fs::write(&path, data).unwrap();
        assert!(!sessions::check(&ctx, &value).unwrap());
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(sessions::check(&ctx, &value).is_err());
}

#[test]
fn ordering_and_browser_rule_edges() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let value = sessions::create(&ctx).unwrap();
    let cookie = format!("other=x; pacer_session={value}; pacer_session=bad");
    let cases = [
        ("OPTIONS", "/health", "wrong", None, None, None, None, 421),
        (
            "OPTIONS",
            "/app/auth",
            "localhost:4317",
            None,
            None,
            None,
            None,
            405,
        ),
        (
            "POST",
            "/v3/ops/x",
            "localhost:4317",
            Some(cookie.as_str()),
            Some("http://localhost:4317"),
            Some("app"),
            Some("none"),
            200,
        ),
        (
            "HEAD",
            "/app/x",
            "localhost:4317",
            Some(cookie.as_str()),
            None,
            None,
            None,
            200,
        ),
        (
            "POST",
            "/app/x",
            "localhost:4317",
            Some(cookie.as_str()),
            Some("http://foreign"),
            Some("app"),
            None,
            403,
        ),
        (
            "GET",
            "/v3/tasks/task_1/session",
            "localhost:4317",
            Some(cookie.as_str()),
            None,
            None,
            None,
            403,
        ),
        (
            "GET",
            "/v3/tasks/task_1/session",
            "localhost:4317",
            Some(cookie.as_str()),
            Some("http://localhost:4317"),
            None,
            None,
            200,
        ),
        (
            "POST",
            "/v3/session/exchange",
            "localhost:4317",
            Some(cookie.as_str()),
            Some("http://localhost:4317"),
            Some("app"),
            None,
            403,
        ),
        (
            "GET",
            "/v3/hello",
            "localhost:4317",
            Some("pacer_session=bad; pacer_session=valid"),
            None,
            None,
            None,
            401,
        ),
    ];
    for (method, path, host, cookie, origin, client, site, status) in cases {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host);
        for (name, value) in [
            ("cookie", cookie),
            ("origin", origin),
            ("x-pacer-client", client),
            ("sec-fetch-site", site),
        ] {
            if let Some(value) = value {
                req = req.header(name, value);
            }
        }
        let decision = auth::classify(&req.body(()).unwrap(), 4317, &token, &ctx);
        match decision {
            Decision::Reject(response) => {
                assert_eq!(response.status().as_u16(), status, "{method} {path}")
            }
            Decision::Forward {
                auth: AuthKind::Cookie,
            } => assert_eq!(status, 200),
            _ => panic!("unexpected decision for {method} {path}"),
        }
    }
    let req = Request::builder()
        .method("POST")
        .uri("/v3/session/exchange")
        .header("host", "localhost:4317")
        .header("authorization", format!("Bearer {token}"))
        .header("cookie", cookie)
        .header("sec-fetch-site", "cross-site")
        .body(())
        .unwrap();
    assert!(matches!(
        auth::classify(&req, 4317, &token, &ctx),
        Decision::Forward {
            auth: AuthKind::Bearer
        }
    ));
}

fn status_of(decision: Decision) -> u16 {
    match decision {
        Decision::Reject(response) => response.status().as_u16(),
        Decision::Forward { .. } => 200,
        Decision::Health | Decision::AppAuth => 0,
    }
}

#[test]
fn repeated_auth_headers_use_fetch_combination() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let cookie = format!("pacer_session={}", sessions::create(&ctx).unwrap());
    for (name, first, second, expected) in [
        ("authorization", format!("Bearer {token}"), "other", 401),
        ("cookie", cookie.clone(), "other=1", 200),
        (
            "origin",
            "http://localhost:4317".into(),
            "http://localhost:4317",
            403,
        ),
        ("sec-fetch-site", "same-origin".into(), "none", 403),
        ("x-pacer-client", "app".into(), "app", 403),
    ] {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/v3/ops/example")
            .header("host", "localhost:4317");
        if name != "authorization" && name != "cookie" {
            builder = builder.header("cookie", &cookie);
        }
        if name != "origin" {
            builder = builder.header("origin", "http://localhost:4317");
        }
        if name != "x-pacer-client" {
            builder = builder.header("x-pacer-client", "app");
        }
        let request = builder
            .header(name, first)
            .header(name, second)
            .body(())
            .unwrap();
        assert_eq!(
            status_of(auth::classify(&request, 4317, &token, &ctx)),
            expected,
            "{name}"
        );
    }
}

#[test]
fn repeated_cookie_fields_preserve_session_order() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let cookie = format!("pacer_session={}", sessions::create(&ctx).unwrap());
    for (first, second, expected) in [
        ("other=1", cookie.as_str(), 200),
        (cookie.as_str(), "other=1", 200),
        ("pacer_session=bad", cookie.as_str(), 401),
        (cookie.as_str(), "pacer_session=bad", 200),
    ] {
        let req = Request::builder()
            .uri("/app/")
            .header("host", "localhost:4317")
            .header("cookie", first)
            .header("cookie", second)
            .body(())
            .unwrap();
        assert_eq!(
            status_of(auth::classify(&req, 4317, &token, &ctx)),
            expected
        );
    }
}

#[test]
fn unnormalized_paths_are_refused_before_any_route_check() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let cookie = format!("pacer_session={}", sessions::create(&ctx).unwrap());
    let request = |path: &str, auth: (&str, &str)| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("host", "127.0.0.1:4317")
            .header(auth.0, auth.1)
            .body(())
            .unwrap()
    };
    let bearer = format!("Bearer {token}");
    for path in [
        "/v3/x/../session/exchange",
        "/v3/./session/exchange",
        "/v3/%2e%2e/v3/session/exchange",
        "/v3/%2E/hello",
        "/v3/tasks%2fx/session",
        "/v3//hello",
        "/v3/x\\..\\hello",
    ] {
        for auth in [
            ("cookie", cookie.as_str()),
            ("authorization", bearer.as_str()),
        ] {
            assert_eq!(
                status_of(auth::classify(&request(path, auth), 4317, &token, &ctx)),
                400,
                "{path} {}",
                auth.0
            );
        }
    }
    // A trailing slash stays a normal path.
    assert_eq!(
        status_of(auth::classify(
            &request("/app/", ("authorization", bearer.as_str())),
            4317,
            &token,
            &ctx
        )),
        200
    );
}

#[test]
fn internal_routes_are_not_public() {
    let (_dir, ctx) = fixture();
    let token = auth::ensure_token(&ctx).unwrap();
    let req = Request::builder()
        .uri("/_internal/plugins?status=1")
        .header("host", "127.0.0.1:4317")
        .header("authorization", format!("Bearer {token}"))
        .body(())
        .unwrap();
    assert_eq!(status_of(auth::classify(&req, 4317, &token, &ctx)), 404);
}

#[test]
fn sessions_expire_against_the_request_time() {
    let (_dir, ctx) = fixture();
    // A listener that started before the session expired: its start-up clock still accepts it.
    let started = Ctx {
        now: pacer_foundation::ctx::unix_now() - sessions::SESSION_SECONDS - 60.0,
        ..ctx
    };
    let value = sessions::create(&started).unwrap();
    assert!(sessions::check(&started, &value).unwrap());
    // Requests use the current clock (serve::mod handles each request with `ctx.at_now()`).
    assert!(!sessions::check(&started.at_now(), &value).unwrap());
}

#[test]
fn independent_agent_websockets_require_local_origin() {
    let (_dir, ctx) = fixture();
    let cookie = sessions::create(&ctx).unwrap();
    for path in [
        "/v3/tasks/task/agent-sessions/00000000-0000-4000-8000-000000000000/session",
        "/v3/terminals/00000000-0000-4000-8000-000000000000/session",
    ] {
        for origin in [
            None,
            Some("http://foreign.invalid"),
            Some("http://127.0.0.1:4317"),
        ] {
            let mut req = Request::builder()
                .uri(path)
                .header("host", "127.0.0.1:4317")
                .header("cookie", format!("pacer_session={cookie}"));
            if let Some(value) = origin {
                req = req.header("origin", value);
            }
            let decision = auth::classify(&req.body(()).unwrap(), 4317, "token", &ctx);
            if origin == Some("http://127.0.0.1:4317") {
                assert!(matches!(
                    decision,
                    Decision::Forward {
                        auth: AuthKind::Cookie
                    }
                ));
            } else {
                let Decision::Reject(response) = decision else {
                    panic!("foreign or absent Origin accepted")
                };
                assert_eq!(response.status(), 403);
            }
        }
    }
}
