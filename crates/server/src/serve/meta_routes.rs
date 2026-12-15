//! Native `/v3/hello`, `/v3/snapshot` and `/v3/session/exchange` routes in the
//! public front door, plus the hello body builder and core build descriptor
//! shared with the stdio door.
use super::auth::AuthKind;
use super::read_cache::SnapshotBuild;
use super::{Listener, proxy, sessions};
use axum::response::IntoResponse;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) use pacer_core_stdio::hello::hello_body;

/// The front door answers `/v3/hello` itself only when Core is down (a `200`
/// with an explicit `coreBuild: null` instead of `502`). With Core up it
/// forwards, so the body stays byte-for-byte the TypeScript reference.
pub(super) async fn hello_route(
    state: &Listener,
    req: axum::http::Request<axum::body::Body>,
    auth: AuthKind,
) -> axum::response::Response {
    if let Some(target) = state.core.target().await {
        return proxy::forward(req, target, auth).await;
    }
    let mut body = hello_body(None).unwrap_or_else(|_| json!({}));
    if let Value::Object(fields) = &mut body {
        fields.entry("coreBuild").or_insert(Value::Null);
    }
    let mut response = (axum::http::StatusCode::OK, axum::Json(body)).into_response();
    response
        .headers_mut()
        .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
    response
}

/// A snapshot builder. With the core off the service composes the snapshot itself (S1.15); with
/// a core it reads the live snapshot from the current core generation over loopback, returning
/// `None` when no core is reachable so the cache serves stale or the route reports `starting`.
///
/// With a `status` cache (the v3 route of a serving listener), the snapshot's `status` is the
/// service's own native status rather than the one Core computed (B12-8, `src/serve/http.ts`
/// `status`). A status the cache cannot yet give leaves Core's value.
pub(crate) fn snapshot_build(
    core: Arc<super::core_child::CoreChild>,
    status: Option<Arc<pacer_status::cache::StatusCache>>,
    ctx: Ctx,
) -> SnapshotBuild {
    Box::new(move || {
        let (core, status, ctx) = (core.clone(), status.clone(), ctx.at_now());
        Box::pin(async move {
            let mut body = if pacer_foundation::core_off::is_off() {
                match crate::native::snapshot_parts::snapshot_wire(&ctx, json!({})).await {
                    Ok(body) => body,
                    Err(error) => {
                        eprintln!("pacer: native snapshot failed: {}", error.message);
                        return None;
                    }
                }
            } else {
                fetch_core_snapshot(&core).await?
            };
            if let Some(status) = status.as_deref() {
                super::read_cache::overlay_status(&mut body, status.get().await);
            }
            Some(body)
        })
    })
}

async fn fetch_core_snapshot(core: &super::core_child::CoreChild) -> Option<Value> {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use hyper_util::{
        client::legacy::{Client, connect::HttpConnector},
        rt::TokioExecutor,
    };
    let (port, token) = core.target().await?;
    let path = "/v3/snapshot";
    let run = async {
        let request = axum::http::Request::builder()
            .method("GET")
            .uri(format!("http://127.0.0.1:{port}{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("accept", "application/json")
            .body(Body::empty())
            .ok()?;
        let client: Client<HttpConnector, Body> =
            Client::builder(TokioExecutor::new()).build_http();
        let response = client.request(request).await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let bytes = response.into_body().collect().await.ok()?.to_bytes();
        serde_json::from_slice(&bytes).ok()
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), run)
        .await
        .ok()
        .flatten()
}

fn starting_snapshot() -> Value {
    json!({
        "protocol": "3.0.0",
        "seq": 0,
        "snapshot": { "service": { "starting": true } }
    })
}

/// `GET /v3/snapshot`. Serves the negotiated read model from a shared
/// stale-while-revalidate cache; a cold core answer reports `starting`.
pub(super) async fn snapshot_route(state: &Listener) -> axum::response::Response {
    let build = snapshot_build(
        Arc::clone(&state.core),
        Some(Arc::clone(&state.status_cache)),
        state.ctx.clone(),
    );
    let body = state
        .snapshot
        .get(build)
        .await
        .unwrap_or_else(starting_snapshot);
    let mut response = (axum::http::StatusCode::OK, axum::Json(body)).into_response();
    response
        .headers_mut()
        .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
    response
}

/// `POST /v3/session/exchange`. Issues an app session cookie. Cookie callers are
/// already refused by `auth::classify` (403), so this only runs for bearer
/// callers who may treat the cookie as a derived identity.
pub(crate) fn session_exchange(ctx: &Ctx) -> axum::response::Response {
    match sessions::create(ctx) {
        Ok(session) => {
            let mut response = axum::http::StatusCode::NO_CONTENT.into_response();
            response
                .headers_mut()
                .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
            response.headers_mut().insert(
                "cache-control",
                axum::http::HeaderValue::from_static("no-store"),
            );
            let cookie = format!(
                "pacer_session={session}; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000"
            );
            // The session is 64 hex characters, so the cookie is always a valid value.
            let Ok(cookie) = axum::http::HeaderValue::from_str(&cookie) else {
                return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            response.headers_mut().insert("set-cookie", cookie);
            response
        }
        Err(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod snapshot_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_status::{
        activity::ActivityRebuilds, compute::StatusRuntime, login_path::LoginPaths,
        readers::BuiltinDoor, usage::NativeUsage,
    };
    use std::{collections::HashMap, sync::Arc};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A Core that answers every request with a snapshot carrying its own status.
    async fn stub_core() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = [0u8; 2048];
                    let _ = stream.read(&mut buffer).await;
                    let body =
                        r#"{"protocol":"3.0.0","seq":1,"snapshot":{"status":{"from":"core"}}}"#;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        port
    }

    /// A standby serve runs no status loop: a cold cache must refresh itself, so the snapshot
    /// carries the native status instead of Core's. Fails without `lazy_refresh_with`.
    #[tokio::test]
    async fn a_cold_cache_on_a_standby_overlays_the_native_status() {
        let home = tempfile::tempdir().unwrap().keep();
        let pacer = home.join(".pacer");
        std::fs::create_dir_all(&pacer).unwrap();
        std::fs::write(
            pacer.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n",
        )
        .unwrap();
        let env = HashMap::from([
            ("HOME".to_owned(), home.to_string_lossy().into_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ]);
        let ctx = Ctx::with(home.clone(), pacer, env, 1_800_000_000.0);
        let door = BuiltinDoor::new();
        let runtime = Arc::new(StatusRuntime {
            usage: NativeUsage::new(door.clone()),
            door,
            login: LoginPaths::new(),
            activity: ActivityRebuilds::new(),
        });
        // The cache `run_serve` builds for every serve, the loop owner or not.
        let cache = crate::native::status_runtime::status_cache(&runtime, &ctx);
        let core = Arc::new(super::super::core_child::CoreChild::at(
            stub_core().await,
            "t",
        ));
        let build = snapshot_build(core, Some(cache), ctx.clone());
        let mut body = None;
        for _ in 0..40 {
            body = build().await;
            if body
                .as_ref()
                .is_some_and(|b| b["snapshot"]["status"]["providers"].is_array())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let status = &body.unwrap()["snapshot"]["status"];
        assert!(status["providers"].is_array(), "{status}");
    }

    /// B4/N13: with the build's exclusions installed, the snapshot's status never ranks a runner
    /// the build refuses (cursor here), and lists it as excluded with the build's reason.
    #[tokio::test]
    async fn the_snapshot_status_excludes_runners_the_build_refuses() {
        crate::native::status_runtime::install_exclusions();
        let home = tempfile::tempdir().unwrap().keep();
        let pacer = home.join(".pacer");
        std::fs::create_dir_all(&pacer).unwrap();
        std::fs::write(
            pacer.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  cursor: {kind: cursor}\nrunners:\n  codex: {}\n  cursor: {}\nrouting:\n  - default: [codex, cursor]\n",
        )
        .unwrap();
        let env = HashMap::from([
            ("HOME".to_owned(), home.to_string_lossy().into_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ]);
        let ctx = Ctx::with(home.clone(), pacer, env, 1_800_000_000.0);
        let door = BuiltinDoor::new();
        let runtime = Arc::new(StatusRuntime {
            usage: NativeUsage::new(door.clone()),
            door,
            login: LoginPaths::new(),
            activity: ActivityRebuilds::new(),
        });
        let cache = crate::native::status_runtime::status_cache(&runtime, &ctx);
        let core = Arc::new(super::super::core_child::CoreChild::at(
            stub_core().await,
            "t",
        ));
        let build = snapshot_build(core, Some(cache), ctx.clone());
        let mut body = None;
        for _ in 0..40 {
            body = build().await;
            if body
                .as_ref()
                .is_some_and(|b| b["snapshot"]["status"]["providers"].is_array())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let status = &body.unwrap()["snapshot"]["status"];
        let executors = &status["executors"];
        let listed = |list: &str| -> Vec<String> {
            executors[list]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .map(|r| r["id"].as_str().unwrap_or_default().to_owned())
                        .collect()
                })
                .unwrap_or_default()
        };
        assert!(!listed("ranked").contains(&"cursor".to_owned()), "{status}");
        assert!(
            !listed("uncertain").contains(&"cursor".to_owned()),
            "{status}"
        );
        let excluded = executors["excluded"].as_array().unwrap();
        let cursor = excluded.iter().find(|r| r["id"] == "cursor").unwrap();
        assert_eq!(
            cursor["reason"], "cursor ACP not verified in this build",
            "{status}"
        );
    }
}
