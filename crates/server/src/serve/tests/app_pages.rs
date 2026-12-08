#![allow(clippy::unwrap_used)]
//! Native parity tests for the app error pages, hop page and code store.
use super::*;
use axum::{body::to_bytes, http::Method};
use sha2::{Digest, Sha256};

async fn body(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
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
fn page_and_script_hashes_equal_the_typescript_constants() {
    // test/app-auth.test.ts:339 pins the stylesheet's base64 sha256; the hop script
    // hash is src/serve/app-routes.ts:29.
    assert_eq!(
        app_pages::style_hash(),
        "tAzoUByN5gUKXM4W8RqXA8BcXbkh1E67hKCtLBkZRm4="
    );
    assert_eq!(
        app_pages::script_hash(),
        "3ukV13AcXycDdfrSmVqp+gHd3LbC9eo9btmZsn4/XQM="
    );
    let csp = app_pages::app_page("Not found.", StatusCode::NOT_FOUND)
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(csp.contains("style-src 'self' 'sha256-tAzoUByN5gUKXM4W8RqXA8BcXbkh1E67hKCtLBkZRm4='"));
    assert!(csp.contains("script-src 'self'"));
    assert!(!csp.contains("unsafe-inline"));
}

#[tokio::test]
async fn app_page_bytes_equal_the_typescript_renderings() {
    for (message, status, expected, ended) in [
        (
            "Session ended. Run `pacer open`.",
            StatusCode::UNAUTHORIZED,
            "8f2c4513594c47b9e1d081a77bb796830e007a43ba9624ed58714edec45836bd",
            true,
        ),
        (
            "This link has expired. Run `pacer open` again.",
            StatusCode::FORBIDDEN,
            "25e1fdf77c2c277bfae8b35ca6ece3aa2b06551c1c9e2576d49cf778969e8f86",
            true,
        ),
        (
            "Forbidden.",
            StatusCode::FORBIDDEN,
            "fb5b6302dbe4926869221cb80ed72e18e9c46290dec425dcb817f8897cc4b294",
            false,
        ),
        (
            "Not found.",
            StatusCode::NOT_FOUND,
            "3612bcc6b1e7688ed34edb67f76d5eb9182e531ff14af6062e0ddb715a7f5145",
            false,
        ),
        (
            "Method not allowed.",
            StatusCode::METHOD_NOT_ALLOWED,
            "a91b2191ce64cded372f83771f4701864235055f1dcc8669e3650b6bcfd56c00",
            false,
        ),
    ] {
        let response = app_pages::app_page(message, status);
        assert_eq!(response.status(), status);
        let bytes = body(response).await;
        assert_eq!(hash(&bytes), expected, "{message} {status}");
        let html = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            html.contains("data-pacer-session-ended=\"true\""),
            ended,
            "{message} {status}"
        );
        assert!(!html.to_ascii_lowercase().contains("<script"));
        assert!(
            html.contains("font: var(--type-body-size)/var(--type-body-line) var(--font-sans)")
        );
        assert!(html.contains("prefers-color-scheme: dark"));
        assert!(html.contains("<a class=\"button\""));
        assert!(html.contains("readonly value=\"pacer open\""));
    }
}

#[tokio::test]
async fn app_page_escapes_html_like_typescript() {
    let response = app_pages::app_page("<script>alert(\"test\")</script>", StatusCode::BAD_REQUEST);
    let bytes = body(response).await;
    assert_eq!(
        hash(&bytes),
        "20e50f6d80305e36f84f003742aa4e371f45747830e94ed371123c7d60083ce4"
    );
    let html = std::str::from_utf8(&bytes).unwrap();
    assert!(html.contains("&lt;script&gt;"));
    assert!(!html.contains("<script>"));
}

#[tokio::test]
async fn hop_page_sets_the_cookie_and_script_csp() {
    let response = app_pages::hop_page("0123456789abcdef0123456789abcdef");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("set-cookie").unwrap(),
        "pacer_session=0123456789abcdef0123456789abcdef; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000"
    );
    assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    assert_eq!(
        response.headers().get("content-type").unwrap(),
        "text/html; charset=utf-8"
    );
    let csp = response
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("script-src 'sha256-3ukV13AcXycDdfrSmVqp+gHd3LbC9eo9btmZsn4/XQM='"));
    assert_eq!(
        String::from_utf8(body(response).await).unwrap(),
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>pacer</title><noscript><meta http-equiv=\"refresh\" content=\"0;url=/app/\"></noscript></head><body><script>location.replace(\"/app/\" + location.hash);</script></body></html>"
    );
}

#[test]
fn a_typescript_written_code_is_redeemed_once_and_expires() {
    let (_dir, mut ctx) = fixture();
    let code = "a".repeat(64);
    let digest = hex::encode(Sha256::digest(code.as_bytes()));
    let store = ctx.pacer_home.join("app");
    std::fs::create_dir_all(&store).unwrap();
    // The exact bytes TypeScript's createCode writes.
    std::fs::write(
        store.join("codes.json"),
        format!(
            "[{{\"hash\":\"{digest}\",\"expiresAt\":{}}}]\n",
            ctx.now + 60.0
        ),
    )
    .unwrap();
    assert!(app_codes::redeem(&ctx, &code).unwrap());
    assert_eq!(
        std::fs::read_to_string(store.join("codes.json")).unwrap(),
        "[]\n"
    );
    assert!(!app_codes::redeem(&ctx, &code).unwrap());
    assert!(!app_codes::redeem(&ctx, "wrong").unwrap());

    // A record whose expiry has passed is ignored, just as app-auth.ts:20 filters it.
    std::fs::write(
        store.join("codes.json"),
        format!(
            "[{{\"hash\":\"{digest}\",\"expiresAt\":{}}}]\n",
            ctx.now + 1.0
        ),
    )
    .unwrap();
    ctx.now += 2.0;
    assert!(!app_codes::redeem(&ctx, &code).unwrap());

    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        std::fs::metadata(store.join("codes.json")).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(std::fs::metadata(&store).unwrap().mode() & 0o777, 0o700);
}

#[test]
fn native_code_creation_is_compatible_with_the_typescript_store() {
    let (_dir, ctx) = fixture();
    let code = app_codes::create(&ctx).unwrap();
    assert_eq!(code.len(), 64);
    let records: Value = serde_json::from_str(
        &std::fs::read_to_string(ctx.pacer_home.join("app/codes.json")).unwrap(),
    )
    .unwrap();
    let record = &records[0];
    assert_eq!(record["hash"], hex::encode(Sha256::digest(code.as_bytes())));
    assert_eq!(record["expiresAt"].as_f64().unwrap(), ctx.now + 60.0);
    assert!(app_codes::redeem(&ctx, &code).unwrap());
    assert!(!app_codes::redeem(&ctx, &code).unwrap());
}

#[test]
fn malformed_and_unrelated_records_do_not_create_a_code() {
    let (_dir, ctx) = fixture();
    let path = ctx.pacer_home.join("app/codes.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for data in [
        "{",
        "{}",
        "[null,{}, {\"hash\":\"bad\",\"expiresAt\":9999999999}]",
        "[{\"hash\":\"ABC\",\"expiresAt\":9999999999}]",
    ] {
        std::fs::write(&path, data).unwrap();
        assert!(!app_codes::redeem(&ctx, "anything").unwrap(), "{data}");
    }
}

#[tokio::test]
async fn asset_misses_and_unsupported_methods_are_native_pages() {
    for (method, path, status, message) in [
        (Method::GET, "/app/missing.js", 404, "Not found."),
        (Method::GET, "/app/missing.js/", 404, "Not found."),
        (Method::POST, "/app/app.js", 405, "Method not allowed."),
    ] {
        let request = Request::builder()
            .method(method.clone())
            .uri(path)
            .body(())
            .unwrap();
        let response = app_assets::route(&request).unwrap_or_else(|| panic!("{method} {path}"));
        assert_eq!(response.status().as_u16(), status, "{method} {path}");
        let bytes = body(response).await;
        let expected = body(app_pages::app_page(
            message,
            StatusCode::from_u16(status).unwrap(),
        ))
        .await;
        assert_eq!(bytes, expected, "{method} {path}");
    }
    // The sign-in route stays in serve::handle so it can redeem a code.
    let request = Request::builder().uri("/app/auth").body(()).unwrap();
    assert!(app_assets::route(&request).is_none());
    // Non-app paths are untouched.
    let request = Request::builder().uri("/v3/attachments").body(()).unwrap();
    assert!(app_assets::route(&request).is_none());
}

#[test]
fn concurrent_redemption_of_one_code_succeeds_once() {
    let (_dir, ctx) = fixture();
    for _ in 0..20 {
        let code = app_codes::create(&ctx).unwrap();
        let wins = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| app_codes::redeem(&ctx, &code).unwrap()))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .filter(|won| *won)
                .count()
        });
        assert_eq!(wins, 1);
    }
}
