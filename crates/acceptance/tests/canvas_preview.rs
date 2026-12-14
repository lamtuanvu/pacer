#![allow(clippy::unwrap_used)]
//! S6.C2 hostile previews through the real loopback HTTP listener; Service owns cleanup.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    os::unix::fs::symlink,
    path::Path,
};
fn op(sb: &Sandbox, s: &Service, name: &str, p: Value) -> Value {
    let r = sb.http(s, name, p);
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["result"].clone()
}
fn raw(s: &Service, method: &str, path: &str, host: &str) -> Vec<u8> {
    raw_with_headers(s, method, path, host, "")
}
fn raw_with_headers(s: &Service, method: &str, path: &str, host: &str, headers: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", s.port)).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}\r\n"
    )
    .unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    bytes
}
fn without_date(bytes: Vec<u8>) -> Vec<u8> {
    let text = String::from_utf8(bytes).unwrap();
    text.split("\r\n")
        .filter(|l| !l.to_ascii_lowercase().starts_with("date:"))
        .collect::<Vec<_>>()
        .join("\r\n")
        .into_bytes()
}
fn project(sb: &Sandbox, s: &Service) -> Value {
    let root = sb.repo().join("design");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("system")).unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/canvas-preview");
    let mut boards = Vec::new();
    for name in ["doctype", "links", "utf16"] {
        fs::copy(
            data.join(format!("{name}.input.html")),
            root.join(format!("{name}.html")),
        )
        .unwrap();
        boards.push(json!({"id":name,"file":format!("{name}.html"),"title":name,"x":0,"y":0,"w":100,"h":100,"status":"draft"}));
    }
    fs::write(
        root.join("canvas.json"),
        json!({"v":1,"name":"Parity","boards":boards}).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("system/icon.svg"),
        "<svg><script>alert(1)</script></svg>",
    )
    .unwrap();
    op(sb, s, "canvas.project.open", json!({"path":root}))
}
#[test]
fn core_off_golden_and_hostile_refusals() {
    let sb = Sandbox::new(Opts::core_off());
    let s = sb.serve();
    let state = project(&sb, &s);
    let token = state["project"]["token"].as_str().unwrap();
    let base = format!("/canvas-preview/{token}/base/");
    let host = format!("127.0.0.1:{}", s.port);
    let missing = without_date(raw(&s, "GET", &format!("{base}missing.html"), &host));
    assert!(missing.starts_with(b"HTTP/1.1 404"));
    assert!(missing.ends_with(b"\r\n\r\n"));
    for path in [
        format!("/canvas-preview/{}/base/doctype.html", "00".repeat(32)),
        "/canvas-preview/short/base/doctype.html".into(),
        format!("/canvas-preview/{token}/unknown/doctype.html"),
        format!("{base}../doctype.html"),
        format!("{base}%2e%2e/doctype.html"),
        format!("{base}%2fdoctype.html"),
        format!("{base}%252e%252e/doctype.html"),
        format!("{base}system/%252fsecret.html"),
        format!("{base}system/bad%zz.svg"),
        format!("{base}a%00.html"),
        format!("{base}system%5cicon.svg"),
        format!("{base}system\\icon.svg"),
    ] {
        assert_eq!(
            without_date(raw(&s, "GET", &path, &host)),
            missing,
            "{path}"
        );
    }
    let credentials = format!(
        "Authorization: Bearer {}\r\nCookie: pacer_session=deadbeef\r\n",
        s.token
    );
    for path in [
        format!("{base}links.html"),
        format!("/canvas-preview/{}/base/links.html", "00".repeat(32)),
    ] {
        assert_eq!(
            without_date(raw_with_headers(&s, "GET", &path, &host, &credentials)),
            without_date(raw(&s, "GET", &path, &host)),
            "credentials must not change preview authorization"
        );
    }
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/canvas-preview");
    // The real service keeps CanvasLoop active. Re-scan on a separate request
    // thread throughout all 20 golden rounds; no preview request is retried.
    let scanning = std::sync::atomic::AtomicBool::new(true);
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let scanner = scope.spawn(|| {
            ready.wait();
            op(
                &sb,
                &s,
                "canvas.project.get",
                json!({"id":state["project"]["id"]}),
            );
            let mut scans = 1;
            while scanning.load(std::sync::atomic::Ordering::Relaxed) {
                op(
                    &sb,
                    &s,
                    "canvas.project.get",
                    json!({"id":state["project"]["id"]}),
                );
                scans += 1;
            }
            scans
        });
        ready.wait();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..20 {
                for (name, theme) in [("doctype", "dark"), ("links", "light"), ("utf16", "")] {
                    let r = sb.http_request(
                        &s,
                        "GET",
                        &format!("{base}{name}.html?theme={theme}"),
                        &[],
                        None,
                    );
                    assert_eq!(r.status, 200, "golden board {name}: {r:?}");
                    assert_eq!(
                        r.bytes,
                        fs::read(data.join(format!("{name}.body.html"))).unwrap(),
                        "{name}"
                    );
                    let headers: std::collections::BTreeMap<String, String> =
                        serde_json::from_slice(
                            &fs::read(data.join(format!("{name}.headers.json"))).unwrap(),
                        )
                        .unwrap();
                    for (key, value) in headers {
                        assert_eq!(r.header(&key), Some(value.as_str()), "{key}");
                    }
                    assert_eq!(r.header("set-cookie"), None);
                    let body = String::from_utf8(r.bytes).unwrap();
                    let first = body.find("<script>").unwrap();
                    assert!(
                        body[first..]
                            .starts_with("<script>(function(){\"use strict\";\nvar w = window")
                    );
                }
            }
        }));
        scanning.store(false, std::sync::atomic::Ordering::Relaxed);
        let scans = scanner.join().unwrap();
        eprintln!(
            "20 golden rounds: 60 GETs, zero 404s, {scans} concurrent scans; CanvasLoop active"
        );
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    });
    let svg = sb.http_request(&s, "GET", &format!("{base}system/icon.svg"), &[], None);
    assert_eq!(svg.status, 200);
    let asset_fixtures: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/canvas-preview/assets.headers.json"
    ))
    .unwrap();
    let expected: std::collections::BTreeMap<String, String> =
        serde_json::from_value(asset_fixtures["svg"]["headers"].clone()).unwrap();
    let actual = svg
        .headers
        .iter()
        .filter(|(key, _)| {
            !["date", "content-length", "connection", "transfer-encoding"].contains(&key.as_str())
        })
        .cloned()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(actual, expected);
    assert_eq!(svg.body, "<svg><script>alert(1)</script></svg>");
    fs::write(sb.home().join("secret.html"), "secret").unwrap();
    fs::remove_file(sb.repo().join("design/doctype.html")).unwrap();
    symlink(
        sb.home().join("secret.html"),
        sb.repo().join("design/doctype.html"),
    )
    .unwrap();
    symlink(sb.home(), sb.repo().join("design/system/out")).unwrap();
    for path in [
        format!("{base}doctype.html"),
        format!("{base}system/out/secret.html"),
    ] {
        assert_eq!(without_date(raw(&s, "GET", &path, &host)), missing);
    }
    let evil = raw(&s, "GET", &format!("{base}links.html"), "evil.example");
    assert!(evil.starts_with(b"HTTP/1.1 421"));
    op(
        &sb,
        &s,
        "canvas.project.close",
        json!({"id":state["project"]["id"]}),
    );
    assert_eq!(
        without_date(raw(&s, "GET", &format!("{base}links.html"), &host)),
        missing
    );
}
#[test]
fn core_on_preserves_ts_forwarding_boundary() {
    let sb = Sandbox::new(Opts::core_on());
    let s = sb.serve();
    let path = format!("/canvas-preview/{}/base/a.html?theme=dark", "ab".repeat(32));
    // serve announces its public port before the child Core has announced its own.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let r = loop {
        let r = sb.http_request(&s, "GET", &path, &[], None);
        if r.status != 502 || std::time::Instant::now() >= deadline {
            break r;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["result"]["forwarded"], true);
    assert_eq!(r.json()["result"]["path"], path);
}
