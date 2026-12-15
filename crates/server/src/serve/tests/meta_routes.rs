#![allow(clippy::unwrap_used)]
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn request(port: u16, method: &str, path: &str, headers: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{headers}\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    String::from_utf8(bytes).unwrap()
}

struct Server {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    fn abort(self) {
        self.task.abort();
    }
}

async fn listener(dir: &tempfile::TempDir, core: Arc<core_child::CoreChild>) -> Server {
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
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            socket,
            Router::new()
                .route("/v3/ops/mode.hold", any(refresh_after_mode))
                .route("/v3/ops/mode.release", any(refresh_after_mode))
                .fallback(any(handle))
                .with_state(state),
        )
        .await;
    });
    Server { port, task }
}

fn bearer() -> String {
    "Authorization: Bearer token\r\n".into()
}

#[tokio::test]
async fn hello_answers_without_core_with_null_build() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(core_child::CoreChild::unavailable());
    let server = listener(&dir, core).await;
    let response = request(server.port, "GET", "/v3/hello", &bearer()).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body: Value = serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["protocol"], "3.0.0");
    assert_eq!(body["coreBuild"], Value::Null);
    assert!(body.get("ops").is_some(), "hello must carry the ops list");
    assert!(
        body.get("events").is_some(),
        "hello must carry the events list"
    );
    server.abort();
}

#[tokio::test]
async fn snapshot_reports_starting_before_the_first_status() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(core_child::CoreChild::unavailable());
    let server = listener(&dir, core).await;
    let response = request(server.port, "GET", "/v3/snapshot", &bearer()).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.to_ascii_lowercase().contains("x-pacer: 1"),
        "{response}"
    );
    let body: Value = serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["protocol"], "3.0.0");
    assert_eq!(body["snapshot"]["service"]["starting"], true);
    // A second read still answers without a live core.
    let second = request(server.port, "GET", "/v3/snapshot", &bearer()).await;
    assert!(second.starts_with("HTTP/1.1 200"), "{second}");
    server.abort();
}

#[tokio::test]
async fn session_exchange_sets_the_cookie() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(core_child::CoreChild::unavailable());
    let server = listener(&dir, core).await;
    let response = request(server.port, "POST", "/v3/session/exchange", &bearer()).await;
    assert!(response.starts_with("HTTP/1.1 204"), "{response}");
    let set_cookie = response
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("set-cookie:"))
        .unwrap_or_else(|| panic!("no set-cookie in {response}"));
    assert!(set_cookie.contains("pacer_session="), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "{set_cookie}");
    assert!(set_cookie.contains("Path=/"), "{set_cookie}");
    assert!(set_cookie.contains("Max-Age=2592000"), "{set_cookie}");
    assert!(
        response
            .to_ascii_lowercase()
            .contains("cache-control: no-store"),
        "{response}"
    );
    server.abort();
}

#[tokio::test]
async fn session_exchange_sets_the_cookie_and_refuses_cookie_callers() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(core_child::CoreChild::unavailable());
    let server = listener(&dir, core).await;
    let response = request(server.port, "POST", "/v3/session/exchange", &bearer()).await;
    assert!(response.starts_with("HTTP/1.1 204"), "{response}");
    let set_cookie = response
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("set-cookie:"))
        .unwrap_or_else(|| panic!("no set-cookie in {response}"));
    let value = set_cookie
        .split(';')
        .next()
        .unwrap()
        .split_once(':')
        .unwrap()
        .1
        .trim();
    assert!(value.starts_with("pacer_session="), "{value}");

    // Cookie callers must be refused (the exchange is bearer-only; auth.rs).
    let refused = request(
        server.port,
        "POST",
        "/v3/session/exchange",
        &format!("Cookie: {value}\r\n"),
    )
    .await;
    assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
    server.abort();
}

#[tokio::test]
async fn snapshot_serves_stale_within_one_second_and_rebuilds_after() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"let seen = 0;
const server = Bun.serve({hostname:'127.0.0.1',port:0,fetch(req){
  const path=new URL(req.url).pathname;
  if(path==='/v3/snapshot'){seen+=1;return Response.json({protocol:'3.0.0',seq:seen,snapshot:{service:{starting:false}}});}
  return new Response('nf',{status:404});
}});
console.log(JSON.stringify({internal:{port:server.port}}));"#;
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
    let server = listener(&dir, core.clone()).await;
    let snapshot_seq = |port: u16| async move {
        let response = request(port, "GET", "/v3/snapshot", &bearer()).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let body: Value = serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        body["seq"].as_i64().unwrap()
    };
    // Cold build.
    assert_eq!(snapshot_seq(server.port).await, 1);
    // Fresh cache hit.
    assert_eq!(snapshot_seq(server.port).await, 1);
    // Expire the 1s cache, then serve stale while rebuilding in the background.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(snapshot_seq(server.port).await, 1);
    // The rebuild runs on a later turn; wait for it to land.
    for _ in 0..100 {
        if snapshot_seq(server.port).await == 2 {
            core.shutdown().await;
            server.abort();
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("snapshot cache did not rebuild after expiry");
}

#[tokio::test]
async fn snapshot_serves_the_live_core_and_rebuilds_after_mode_hold() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"let seen = 0;
const server = Bun.serve({hostname:'127.0.0.1',port:0,fetch(req){
  const path=new URL(req.url).pathname;
  if(path.startsWith('/v3/ops/')){return Response.json({result:true});}
  if(path==='/v3/snapshot'){seen+=1;return Response.json({protocol:'3.0.0',seq:seen,snapshot:{service:{starting:false}}});}
  return new Response('nf',{status:404});
}});
console.log(JSON.stringify({internal:{port:server.port}}));"#;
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
    let server = listener(&dir, core.clone()).await;
    let snapshot_seq = |port: u16| async move {
        let response = request(port, "GET", "/v3/snapshot", &bearer()).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let body: Value = serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        body["seq"].as_i64().unwrap()
    };
    assert_eq!(snapshot_seq(server.port).await, 1);
    // mode.hold refreshes the shared snapshot cache, so the next read sees a
    // fresh core answer rather than the cache built for the first request.
    let hold = request(
        server.port,
        "POST",
        "/v3/ops/mode.hold",
        "Authorization: Bearer token\r\nContent-Type: application/json\r\nContent-Length: 37\r\n\r\n{\"mode\":\"strict\",\"until\":99999999999}",
    )
    .await;
    assert!(hold.starts_with("HTTP/1.1 200"), "{hold}");
    // The reply waits for the rebuild (as http.ts does), so no sleep is needed.
    assert_eq!(snapshot_seq(server.port).await, 2);
    core.shutdown().await;
    server.abort();
}
