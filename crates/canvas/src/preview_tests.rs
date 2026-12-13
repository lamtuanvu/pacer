#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
use std::fs;

fn fixture() -> (tempfile::TempDir, Ctx, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("design");
    fs::create_dir(&root).unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1.0,
    );
    let db = store::db(&ctx).unwrap();
    let token = "ab".repeat(32);
    db.execute(
        "INSERT INTO canvas_projects(id,root,name,token,opened_at) VALUES('p',?,'Parity',?,1)",
        rusqlite::params![root.to_str(), token],
    )
    .unwrap();
    db.execute(
        "INSERT INTO canvas_views(project_id,view,root,state) VALUES('p','base',?,'ok')",
        [root.to_str()],
    )
    .unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Parity","boards":[{"id":"a","file":"a.html","title":"A","x":0,"y":0,"w":100,"h":100,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("a.html"), b"<!doctype html><p>Hello</p>").unwrap();
    (dir, ctx, token)
}
#[test]
fn refusals_are_identical_and_close_revokes() {
    let (_dir, ctx, token) = fixture();
    let missing = handle(
        &ctx,
        "GET",
        &format!("/canvas-preview/{token}/base/missing.html"),
        "",
        usize::MAX,
    );
    for path in [
        format!("/canvas-preview/{}/base/a.html", "00".repeat(32)),
        "/canvas-preview/short/base/a.html".into(),
        format!("/canvas-preview/{token}/unknown/a.html"),
        format!("/canvas-preview/{token}/base/%2f"),
        format!("/canvas-preview/{token}/base/a%00.html"),
        format!("/canvas-preview/{token}/base/system%5cicon.svg"),
        format!("/canvas-preview/{token}/base/system\\icon.svg"),
        format!("/canvas-preview/{token}/base/%2e%2e/a.html"),
        format!("/canvas-preview/{token}/base/%252e%252e/a.html"),
    ] {
        let reply = handle(&ctx, "GET", &path, "", usize::MAX);
        assert_eq!(reply.status, 404, "{path}");
        assert_eq!(reply.headers, missing.headers);
        assert!(reply.body.is_empty());
    }
    crate::scan::close(&ctx, "p").unwrap();
    let reply = handle(
        &ctx,
        "GET",
        &format!("/canvas-preview/{token}/base/a.html"),
        "",
        usize::MAX,
    );
    assert_eq!(reply.status, 404);
    assert!(reply.body.is_empty());
}
#[test]
fn ts_golden_boards_headers_and_bytes() {
    let (_dir, ctx, token) = fixture();
    let root = ctx.home.join("design");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/canvas-preview");
    for (name, theme) in [("doctype", "dark"), ("links", "light"), ("utf16", "")] {
        fs::write(
            root.join("a.html"),
            fs::read(data.join(format!("{name}.input.html"))).unwrap(),
        )
        .unwrap();
        let reply = handle(
            &ctx,
            "GET",
            &format!("/canvas-preview/{token}/base/a.html"),
            &format!("theme={theme}"),
            usize::MAX,
        );
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.body,
            fs::read(data.join(format!("{name}.body.html"))).unwrap(),
            "{name}"
        );
        let expected: std::collections::BTreeMap<String, String> =
            serde_json::from_slice(&fs::read(data.join(format!("{name}.headers.json"))).unwrap())
                .unwrap();
        assert_eq!(
            reply
                .headers
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>(),
            expected
        );
    }
}
#[test]
fn head_limits_assets_revisions_and_jail() {
    use std::os::unix::fs::symlink;
    let (_dir, ctx, token) = fixture();
    let root = ctx.home.join("design");
    let path = format!("/canvas-preview/{token}/base/a.html");
    let get = handle(&ctx, "GET", &path, "theme=dark", usize::MAX);
    let head = handle(&ctx, "HEAD", &path, "theme=dark", usize::MAX);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert!(
        head.headers
            .contains(&("content-length".into(), get.body.len().to_string()))
    );
    assert_eq!(handle(&ctx, "GET", &path, "", 1).status, 413);
    let db = store::db(&ctx).unwrap();
    let bytes = fs::read(root.join("a.html")).unwrap();
    store::revision(&ctx, &db, "p", "base", "a.html", &bytes, "agent").unwrap();
    // Compare without a theme on both requests.
    assert_eq!(
        handle(
            &ctx,
            "GET",
            &path,
            &format!("rev={}", files::hash(&bytes)),
            usize::MAX
        )
        .body,
        handle(&ctx, "GET", &path, "", usize::MAX).body
    );
    fs::create_dir(root.join("system")).unwrap();
    fs::write(
        root.join("system/icon.svg"),
        "<svg><script>alert(1)</script></svg>",
    )
    .unwrap();
    let svg = handle(
        &ctx,
        "GET",
        &format!("/canvas-preview/{token}/base/system/icon.svg"),
        "",
        usize::MAX,
    );
    assert_eq!(svg.status, 200);
    assert!(
        svg.headers
            .iter()
            .any(|(k, v)| k == "content-security-policy" && v.contains("script-src 'none'"))
    );
    fs::write(ctx.home.join("outside.html"), "secret").unwrap();
    fs::remove_file(root.join("a.html")).unwrap();
    symlink(ctx.home.join("outside.html"), root.join("a.html")).unwrap();
    assert_eq!(handle(&ctx, "GET", &path, "", usize::MAX).status, 404);
}

#[test]
fn all_asset_headers_equal_ts_get_and_head() {
    let (_dir, ctx, token) = fixture();
    let root = ctx.home.join("design");
    fs::create_dir(root.join("system")).unwrap();
    let fixtures: serde_json::Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/canvas-preview/assets.headers.json"
    ))
    .unwrap();
    for (ext, fixture) in fixtures.as_object().unwrap() {
        fs::write(
            root.join(format!("system/asset.{ext}")),
            fixture["input"].as_str().unwrap(),
        )
        .unwrap();
        for (method, key) in [("GET", "headers"), ("HEAD", "headHeaders")] {
            let reply = handle(
                &ctx,
                method,
                &format!("/canvas-preview/{token}/base/system/asset.{ext}"),
                "",
                usize::MAX,
            );
            assert_eq!(reply.status, 200);
            let expected: std::collections::BTreeMap<String, String> =
                serde_json::from_value(fixture[key].clone()).unwrap();
            assert_eq!(
                reply
                    .headers
                    .into_iter()
                    .collect::<std::collections::BTreeMap<_, _>>(),
                expected,
                "{method} {ext}"
            );
        }
    }
}

#[test]
fn malformed_head_comments_and_bom_keep_guard_first() {
    let (_dir, ctx, token) = fixture();
    let guard = format!(
        "<script>{}</script><script>{}</script>",
        include_str!("../assets/guard.js"),
        include_str!("../assets/bridge.js")
    );
    for (input, prefix) in [
        ("<head data-x='><script>evil()</script>'><body>x", ""),
        ("<head<!--><script>evil()</script>", ""),
        ("<!--unterminated <script>evil()</script>", ""),
        (
            "<!--><!doctype html><head><script>evil()</script>",
            "<!--><!doctype html>",
        ),
        (
            "<!---><!doctype html><script>evil()</script>",
            "<!---><!doctype html>",
        ),
        (
            "<!--lead--!><!doctype html><head>",
            "<!--lead--!><!doctype html>",
        ),
        ("\u{feff}<head><script>evil()</script>", "\u{feff}"),
        (
            "\u{feff} <!--lead--><!DOCTYPE html><head>",
            "\u{feff} <!--lead--><!DOCTYPE html>",
        ),
        (
            "<!doctype html PUBLIC \"> <script>evil()</script>\"><head>",
            "<!doctype html PUBLIC \">",
        ),
    ] {
        fs::write(ctx.home.join("design/a.html"), input).unwrap();
        let reply = handle(
            &ctx,
            "GET",
            &format!("/canvas-preview/{token}/base/a.html"),
            "",
            usize::MAX,
        );
        assert_eq!(reply.status, 200);
        let body = String::from_utf8(reply.body).unwrap();
        assert!(body.starts_with(&format!("{prefix}{guard}")), "{input:?}");
        assert_eq!(body.find("<script>"), Some(prefix.len()), "{input:?}");
    }
}

#[test]
fn token_lookup_uses_constant_time_comparison() {
    // Functional refusal tests cannot distinguish ordinary equality from ct_eq.
    // Pin the route's call to subtle and exercise all secret-byte mismatch positions.
    let source = include_str!("preview.rs");
    let lookup = source
        .split("fn project_by_token(")
        .nth(1)
        .unwrap()
        .split("fn segment(")
        .next()
        .unwrap();
    assert!(source.contains("use subtle::ConstantTimeEq;"));
    assert!(lookup.contains("candidate.as_bytes().ct_eq(token.as_bytes())"));
    let token = [b'a'; 64];
    assert!(bool::from(token.ct_eq(&token)));
    for at in 0..token.len() {
        let mut other = token;
        other[at] = b'b';
        assert!(!bool::from(token.ct_eq(&other)), "{at}");
    }
    assert!(!bool::from(token.as_slice().ct_eq(&token[..63])));
}

#[test]
fn unchanged_preview_survives_scan_between_writes() {
    let (_dir, ctx, token) = fixture();
    let db = store::db(&ctx).unwrap();
    crate::scan::scan(&ctx, &db, "p").unwrap();
    let path = format!("/canvas-preview/{token}/base/a.html");
    for _ in 0..20 {
        // Force a real removal before the pause, alongside the unchanged base.
        db.execute("INSERT INTO canvas_views(project_id,view,root,state) VALUES('p','gone','gone','missing')", []).unwrap();
        crate::scan::scan_with_writes_hook(&ctx, &db, "p", || {
            // The scanner cannot finish its writes until this independent reader
            // has completed. There is no scheduling window or HTTP retry.
            std::thread::scope(|scope| {
                let reply = scope
                    .spawn(|| handle(&ctx, "GET", &path, "", usize::MAX))
                    .join()
                    .unwrap();
                assert_eq!(
                    reply.status, 200,
                    "valid unchanged view vanished during scan"
                );
            });
        })
        .unwrap();
    }
}
