#![allow(clippy::unwrap_used)]
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

async fn request(port: u16, method: &str, path: &str, headers: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    stream.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{headers}\r\n").as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn public_listener_routes_static_and_forwards_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let core = Arc::new(core_child::CoreChild::spawn(vec![], HashMap::new(), None));
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let session = sessions::create(&ctx.at_now()).unwrap();
    let code = app_codes::create(&ctx.at_now()).unwrap();
    let state = Arc::new(Listener {
        core: core.clone(),
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry(""),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    let bearer = "Authorization: Bearer token\r\n";
    for headers in [
        format!("Cookie: other=1\r\nCookie: pacer_session={session}\r\n"),
        format!("Cookie: pacer_session={session}\r\nCookie: other=1\r\n"),
    ] {
        let response = request(port, "GET", "/app/", &headers).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    }
    for (method, path, headers, status) in [
        ("GET", "/app/", bearer, "200"),
        ("HEAD", "/app/app.js", bearer, "200"),
        ("GET", "/app/app.js", bearer, "200"),
        ("GET", "/v3/hello", "", "401"),
        ("GET", "/app/auth", bearer, "403"),
        ("GET", "/app/missing.js", bearer, "404"),
        ("GET", "/app/missing.js/", bearer, "404"),
        ("GET", "/v3/attachments", bearer, "404"),
        ("GET", "/v2/tasks", bearer, "404"),
        (
            "GET",
            "/v3/tasks/one/session",
            "Authorization: Bearer token\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n",
            "404",
        ),
    ] {
        let response = request(port, method, path, headers).await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{method} {path}: {response}"
        );
        if status == "200" {
            assert!(
                response
                    .to_ascii_lowercase()
                    .contains("content-security-policy:"),
                "{method} {path}"
            );
        }
    }
    // A one-time sign-in code redeems natively and sets the session cookie; a replay
    // cannot mint a second session. Neither reaches Core.
    let sign_in = format!("/app/auth?code={code}");
    let response = request(port, "GET", &sign_in, bearer).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response
            .to_ascii_lowercase()
            .contains("set-cookie: pacer_session="),
        "{response}"
    );
    assert!(!response.contains("core:"), "{response}");
    let replay = request(port, "GET", &sign_in, bearer).await;
    assert!(replay.starts_with("HTTP/1.1 403"), "{replay}");
    assert!(!replay.contains("core:"), "{replay}");

    let first = request(port, "GET", "/app/app.js", bearer).await;
    let etag = first
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .unwrap();
    let repeated = format!("{bearer}If-None-Match: {etag}\r\nIf-None-Match: \"other\"\r\n");
    let response = request(port, "GET", "/app/app.js", &repeated).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    core.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn host_effects_bridge_to_core_over_http() {
    // Admitted host.check, host.clean, host.repo.setup and host.terminal requests reach Core's
    // whole-operation host effects bridge; refusals and dry runs never reach Core.
    let script = r#"const server = Bun.serve({hostname:'127.0.0.1',port:0,async fetch(req){const path=new URL(req.url).pathname;const body=await req.text();return Response.json({result:{path,body:body?JSON.parse(body):null}})}});console.log(JSON.stringify({internal:{port:server.port}}));"#;
    let bun = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("bun"))
        .find(|path| path.is_file())
        .unwrap();
    let core = Arc::new(core_child::CoreChild::spawn(
        vec![
            bun.to_string_lossy().into_owned(),
            "-e".into(),
            script.into(),
        ],
        HashMap::new(),
        None,
    ));
    for _ in 0..100 {
        if core.target().await.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(core.target().await.is_some(), "fixture core did not start");
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    std::fs::create_dir_all(ctx.pacer_home.clone()).unwrap();
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nhosts:\n  dev:\n    ssh: dev.example.invalid\n    repos:\n      github.com/acme/app: ~/app\n",
    )
    .unwrap();
    let state = Arc::new(Listener {
        core: core.clone(),
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry(""),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    let post = |op: &str, body: &str| {
        let headers = format!(
            "Authorization: Bearer token\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let path = format!("/v3/ops/{op}");
        async move { request(port, "POST", &path, &headers).await }
    };
    let setup = r#"{"alias":"dev","key":"github.com/acme/app","consent":true}"#;
    let response = post("host.repo.setup", setup).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let bridged = format!(
        r#"{{"path":"/_internal/host-effects","body":{{"request":{{"kind":"host.repo.setup","params":{setup}}}}}}}"#
    );
    assert!(response.contains(&bridged), "{response}");
    for refused in [
        r#"{"alias":"dev","key":"github.com/acme/app"}"#,
        r#"{"alias":"nosuchhost","key":"github.com/acme/app","consent":true}"#,
        r#"{"alias":"dev","key":"github.com/acme/other","consent":true}"#,
    ] {
        let response = post("host.repo.setup", refused).await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(!response.contains("\"path\""), "{response}");
    }
    for op in ["host.check", "host.clean", "host.terminal"] {
        let response = post(op, r#"{"alias":"dev"}"#).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{op}: {response}");
        let bridged = format!(
            r#"{{"path":"/_internal/host-effects","body":{{"request":{{"kind":"{op}","params":{{"alias":"dev"}}}}}}}}"#
        );
        assert!(response.contains(&bridged), "{op}: {response}");
        let refused = post(op, r#"{"alias":"nosuchhost"}"#).await;
        assert!(
            refused.contains("unknown host nosuchhost"),
            "{op}: {refused}"
        );
        assert!(!refused.contains("\"path\""), "{op}: {refused}");
    }
    let dry = post("host.clean", r#"{"alias":"dev","dry_run":true}"#).await;
    assert!(dry.contains(r#"{"result":{"worktrees":[]}}"#), "{dry}");
    core.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn public_listener_forwards_to_available_core() {
    let script = r#"const server = Bun.serve({hostname:'127.0.0.1',port:0,fetch(req,s){const path=new URL(req.url).pathname;if(path.endsWith('/session')){if(s.upgrade(req,{data:req.headers.get('x-test')}))return;return new Response('upgrade required',{status:426})}return new Response('core:'+path,{status:path.includes('missing.js')?404:200})},websocket:{message(ws,message){ws.send(message === 'headers' ? ws.data : message)}}});console.log(JSON.stringify({internal:{port:server.port}}));"#;
    let bun = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("bun"))
        .find(|path| path.is_file())
        .unwrap();
    let core = Arc::new(core_child::CoreChild::spawn(
        vec![
            bun.to_string_lossy().into_owned(),
            "-e".into(),
            script.into(),
        ],
        HashMap::new(),
        None,
    ));
    for _ in 0..100 {
        if core.target().await.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(core.target().await.is_some(), "fixture core did not start");
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let state = Arc::new(Listener {
        core: core.clone(),
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry(""),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    for (path, status) in [("/v3/runs/run_aaaaaaaaaa/artifacts/art_aaaaaaaaaa", "404")] {
        // Stored artifacts use the shared native store even while Core is available.
        let response = request(port, "GET", path, "Authorization: Bearer token\r\n").await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{path}: {response}"
        );
        assert!(
            !response.contains(&format!("core:{path}")),
            "{path}: {response}"
        );
    }
    // The sign-in hop and app error pages are native even while Core is available.
    for (path, status) in [("/app/auth", "403"), ("/app/missing.js/", "404")] {
        let response = request(port, "GET", path, "Authorization: Bearer token\r\n").await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{path}: {response}"
        );
        assert!(!response.contains("core:"), "{path}: {response}");
    }
    // Attachments used to fall through to Core; the front door owns them now.
    let attachments = request(
        port,
        "GET",
        "/v3/attachments",
        "Authorization: Bearer token\r\n",
    )
    .await;
    assert!(attachments.starts_with("HTTP/1.1 404"), "{attachments}");
    assert!(!attachments.contains("core:"), "{attachments}");
    for (path, expected) in [
        ("/v3/tasks/one/session", 404),
        (
            "/v3/tasks/one/agent-sessions/12345678-1234-1234-1234-123456789abc/session",
            404,
        ),
        (
            "/v3/terminals/12345678-1234-1234-1234-123456789abc/session",
            404,
        ),
    ] {
        let mut upgrade = format!("ws://127.0.0.1:{port}{path}")
            .into_client_request()
            .unwrap();
        upgrade
            .headers_mut()
            .insert("authorization", "Bearer token".parse().unwrap());
        upgrade
            .headers_mut()
            .append("x-test", "first".parse().unwrap());
        upgrade
            .headers_mut()
            .append("x-test", "second".parse().unwrap());
        // Session WebSockets are handled natively and never reach the core: missing
        // resources answer the native resolution status, not a core upgrade.
        let err = tokio_tungstenite::connect_async(upgrade).await.unwrap_err();
        let status = match err {
            tokio_tungstenite::tungstenite::Error::Http(response) => response.status().as_u16(),
            other => panic!("expected HTTP error, got {other:?}"),
        };
        assert_eq!(status, expected, "{path}");
    }
    core.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn v2_is_gone_with_no_deprecation_headers_and_hello_has_no_previous() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let core = Arc::new(core_child::CoreChild::spawn(vec![], HashMap::new(), None));
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let state = Arc::new(Listener {
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        core,
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry(""),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    let bearer = "Authorization: Bearer token\r\n";
    // Protocol 2 was removed: every method and path under /v2 is a 404 naming v3.
    for (method, path) in [
        ("GET", "/v2/hello"),
        ("GET", "/v2/snapshot"),
        ("GET", "/v2/events"),
        ("POST", "/v2/ops/task.list"),
        ("POST", "/v2/session/exchange"),
        ("GET", "/v2/tasks/t-1/session"),
    ] {
        let response = request(port, method, path, bearer).await.to_lowercase();
        assert!(
            response.starts_with("http/1.1 404"),
            "{method} {path}: {response}"
        );
        assert!(response.contains("use /v3"), "{method} {path}: {response}");
        assert!(!response.contains("deprecation:"), "{response}");
        assert!(!response.contains("sunset:"), "{response}");
    }
    let hello = request(port, "GET", "/v3/hello", bearer).await;
    assert!(hello.starts_with("HTTP/1.1 200"), "{hello}");
    assert!(!hello.contains("previous"), "{hello}");
    assert!(!hello.contains("removedIn"), "{hello}");
    assert!(!hello.to_lowercase().contains("deprecation:"), "{hello}");
    server.abort();
}

async fn request_with_body(
    port: u16,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> String {
    let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn attachments_upload_list_download_and_delete_with_the_core_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let draft = {
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
        pacer_store::attachments::create_draft(&mut store, ctx.now).unwrap()
    };
    let session = sessions::create(&ctx.at_now()).unwrap();
    // No Core argv: every non-native path reports 502, so a successful
    // attachment flow proves the front door owns these routes.
    let core = Arc::new(core_child::CoreChild::spawn(vec![], HashMap::new(), None));
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let state = Arc::new(Listener {
        core: core.clone(),
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry(""),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    let bearer = "Authorization: Bearer token\r\n";
    let upload_path = format!("/v3/attachments?draft={draft}&batch=one");
    let unauthenticated = request(port, "GET", &upload_path, "").await;
    assert!(
        unauthenticated.starts_with("HTTP/1.1 401"),
        "{unauthenticated}"
    );
    let foreign_origin = request_with_body(
        port,
        "POST",
        &upload_path,
        &format!(
            "Cookie: pacer_session={session}\r\nOrigin: https://foreign.invalid\r\nX-Pacer-Client: app\r\n"
        ),
        "hello",
    )
    .await;
    assert!(
        foreign_origin.starts_with("HTTP/1.1 403"),
        "{foreign_origin}"
    );
    let headers = format!("{bearer}X-Pacer-Filename: hello%2Etxt\r\nContent-Type: text/plain\r\n");
    let created = request_with_body(port, "POST", &upload_path, &headers, "hello").await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let id = created
        .lines()
        .last()
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|value| value["id"].as_str().map(str::to_owned))
        .unwrap();
    assert!(created.contains("\"name\":\"hello.txt\""), "{created}");

    let listing = request(
        port,
        "GET",
        &format!("/v3/attachments?draft={draft}"),
        bearer,
    )
    .await;
    assert!(listing.starts_with("HTTP/1.1 200"), "{listing}");
    assert!(listing.contains(&id), "{listing}");

    let downloaded = request(
        port,
        "GET",
        &format!("/v3/attachments/{id}?draft={draft}"),
        bearer,
    )
    .await;
    assert!(downloaded.starts_with("HTTP/1.1 200"), "{downloaded}");
    assert!(
        downloaded
            .to_ascii_lowercase()
            .contains("x-content-type-options: nosniff"),
        "{downloaded}"
    );
    assert!(downloaded.ends_with("hello"), "{downloaded}");

    let deleted = request(
        port,
        "DELETE",
        &format!("/v3/attachments/{id}?draft={draft}"),
        bearer,
    )
    .await;
    assert!(deleted.starts_with("HTTP/1.1 204"), "{deleted}");

    let listing = request(
        port,
        "GET",
        &format!("/v3/attachments?draft={draft}"),
        bearer,
    )
    .await;
    assert!(listing.ends_with("[]"), "{listing}");
    core.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn work_grant_scoped_serve_never_answers_meta_routes_natively() {
    // Core refuses every non-op route with 403 not_allowed in a work-grant scoped
    // serve (src/api/http.ts handleV2), so the native hello, snapshot and session
    // exchange must not answer there; with Core down they reach the final hop.
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let core = Arc::new(core_child::CoreChild::spawn(vec![], HashMap::new(), None));
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let state = Arc::new(Listener {
        core: core.clone(),
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry("*"),
        scoped_work: true,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    let bearer = "Authorization: Bearer token\r\nContent-Length: 0\r\n";
    for (method, path) in [
        ("POST", "/v3/session/exchange"),
        ("GET", "/v3/snapshot"),
        ("GET", "/v3/hello"),
    ] {
        let response = request(port, method, path, bearer).await;
        assert!(
            response.starts_with("HTTP/1.1 502"),
            "{method} {path}: {response}"
        );
        assert!(
            !response.to_ascii_lowercase().contains("set-cookie"),
            "{method} {path}: {response}"
        );
    }
    core.shutdown().await;
    server.abort();
}
