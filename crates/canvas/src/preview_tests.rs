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
