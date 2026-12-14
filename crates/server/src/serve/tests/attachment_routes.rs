#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

fn ctx(dir: &std::path::Path) -> Ctx {
    Ctx::with(
        dir.into(),
        dir.join("pacer"),
        HashMap::new(),
        1_800_000_000.0,
    )
}

async fn body(response: Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

#[test]
fn paths_and_filename_encoding_match_the_typescript_route() {
    assert!(is_attachment_path("/v3/attachments"));
    assert!(is_attachment_path("/v3/attachments/one"));
    assert!(!is_attachment_path("/v3/attachments/one/two"));
    assert!(!is_attachment_path("/v3/attachment"));
    assert_eq!(decode_component("hello%2Etxt").unwrap(), "hello.txt");
    assert_eq!(decode_component("hello.txt").unwrap(), "hello.txt");
    assert_eq!(
        decode_component("%ZZ").unwrap_err().message,
        "Invalid filename encoding"
    );
    assert_eq!(
        decode_component("%C3").unwrap_err().code,
        Code::InvalidInput
    );
    assert_eq!(encode_component("a b/é"), "a%20b%2F%C3%A9");
    assert_eq!(encode_component("!~*'()"), "!~*'()");
}

#[tokio::test]
async fn upload_list_download_delete_and_method_guards() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let draft = {
        let mut store = store(&ctx).unwrap();
        attachments::create_draft(&mut store, ctx.now).unwrap()
    };

    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/v3/attachments?draft={draft}&batch=one"))
        .header("x-pacer-filename", "hello%2Etxt")
        .header("content-type", "text/plain")
        .body(Body::from("hello"))
        .unwrap();
    let created = handle(request, &ctx).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_slice(&body(created).await).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["name"], "hello.txt");
    assert_eq!(created["mime"], "text/plain");
    assert_eq!(created["size"], 5);

    let listing = handle(
        Request::builder()
            .uri(format!("/v3/attachments?draft={draft}"))
            .body(Body::empty())
            .unwrap(),
        &ctx,
    )
    .await;
    assert_eq!(listing.status(), StatusCode::OK);
    let listing: Value = serde_json::from_slice(&body(listing).await).unwrap();
    assert_eq!(listing[0]["id"], id);

    let downloaded = handle(
        Request::builder()
            .uri(format!("/v3/attachments/{id}?draft={draft}"))
            .body(Body::empty())
            .unwrap(),
        &ctx,
    )
    .await;
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(downloaded.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        downloaded.headers()["content-security-policy"],
        "default-src 'none'"
    );
    assert_eq!(downloaded.headers()["cache-control"], "no-store");
    assert_eq!(
        downloaded.headers()["content-disposition"],
        "attachment; filename*=UTF-8''hello.txt"
    );
    assert_eq!(body(downloaded).await, b"hello");

    let foreign = handle(
        Request::builder()
            .uri(format!("/v3/attachments/{id}?draft=foreign"))
            .body(Body::empty())
            .unwrap(),
        &ctx,
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);

    let removed = handle(
        Request::builder()
            .method(Method::DELETE)
            .uri(format!("/v3/attachments/{id}?draft={draft}"))
            .body(Body::empty())
            .unwrap(),
        &ctx,
    )
    .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);

    let listing = handle(
        Request::builder()
            .uri(format!("/v3/attachments?draft={draft}"))
            .body(Body::empty())
            .unwrap(),
        &ctx,
    )
    .await;
    let listing: Value = serde_json::from_slice(&body(listing).await).unwrap();
    assert_eq!(listing, json!([]));

    let wrong_method = handle(
        Request::builder()
            .method(Method::PUT)
            .uri("/v3/attachments")
            .body(Body::empty())
            .unwrap(),
        &ctx,
    )
    .await;
    assert_eq!(wrong_method.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body(wrong_method).await, b"Method not allowed");
}

#[tokio::test]
async fn a_bad_filename_is_refused_before_any_bytes_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let draft = {
        let mut store = store(&ctx).unwrap();
        attachments::create_draft(&mut store, ctx.now).unwrap()
    };
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/v3/attachments?draft={draft}&batch=one"))
        .header("x-pacer-filename", "bad%ZZ")
        .header("content-type", "text/plain")
        .body(Body::from("hello"))
        .unwrap();
    let response = handle(request, &ctx).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value: Value = serde_json::from_slice(&body(response).await).unwrap();
    assert_eq!(value["error"]["code"], "invalid_input");
    assert_eq!(value["error"]["message"], "Invalid filename encoding");
}
