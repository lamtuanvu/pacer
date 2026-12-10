//! Native `/v3/hello`, `/v3/snapshot` and `/v3/session/exchange` routes in the
//! public front door, plus the hello body builder and core build descriptor
//! shared with the stdio door.
use super::auth::AuthKind;
use super::read_cache::SnapshotBuild;
use super::{Listener, proxy, sessions};
use crate::core_secrets;
use axum::response::IntoResponse;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// Generated from the TypeScript hello body; the parity test catches drift.
/// Two fields are never in the generated file. `pacer` changes with every
/// release, so it is package.json's version, which the TypeScript hello reports
/// too (`pkg.version`), even when the build was given another one. The
/// body's `coreBuild` describes the running core, so it comes from the core
/// itself, once per connection.
pub(crate) fn hello_body(core_build: Option<&Value>) -> io::Result<Value> {
    let bodies: Value = serde_json::from_str(include_str!("../stdio_hello.json"))?;
    let Value::Object(fields) = &bodies["v3"] else {
        return Err(io::Error::other("stdio_hello.json has no hello body"));
    };
    let mut ordered = serde_json::Map::new();
    if let Some(build) = core_build {
        ordered.insert("coreBuild".into(), build.clone());
    }
    for (key, value) in fields {
        ordered.insert(key.clone(), value.clone());
        // TypeScript sends `pacer` right after the protocol version.
        if key == "protocol" {
            ordered.insert("pacer".into(), env!("PACER_PACKAGE_VERSION").into());
        }
    }
    Ok(Value::Object(ordered))
}

/// The core's build descriptor, read with `--pacer-component-descriptor` on first use.
pub(crate) struct CoreBuild<'a> {
    /// False in core-off mode: there is no core to ask, so the descriptor is absent.
    pub(crate) enabled: bool,
    /// The core answers hello itself (scoped work or a forwarding override).
    pub(crate) forward_hello: bool,
    pub(crate) program: &'a str,
    pub(crate) prefix: &'a [String],
    pub(crate) env: &'a HashMap<String, String>,
    pub(crate) value: OnceCell<Option<Value>>,
}
impl CoreBuild<'_> {
    pub(crate) async fn get(&self) -> Option<&Value> {
        self.value
            .get_or_init(|| async {
                if !self.enabled {
                    return None;
                }
                // A hung core must not hold hello and every request behind it.
                let output = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    tokio::process::Command::new(self.program)
                        .args(self.prefix)
                        .arg("--pacer-component-descriptor")
                        .envs(self.env)
                        .env_remove(core_secrets::ANNOUNCE_ENV)
                        .stdin(std::process::Stdio::null())
                        .stderr(std::process::Stdio::inherit())
                        .kill_on_drop(true)
                        .output(),
                )
                .await;
                match output {
                    Ok(Ok(output)) if output.status.success() => {
                        serde_json::from_slice::<Value>(&output.stdout).ok()
                    }
                    _ => {
                        eprintln!("pacer: core build descriptor unavailable");
                        None
                    }
                }
            })
            .await
            .as_ref()
    }
}

/// The one accepted protocol. Protocol 2 was removed (S8.2); the message names v3 so a
/// client written for the old default learns what to send.
pub(crate) const REMOVED_PROTOCOL_2: &str =
    "protocol 2 (v2) was removed; use protocol 3 (v3): send hello with {\"protocol\":3}";
pub(crate) const NEEDS_PROTOCOL_3: &str = "protocol must be 3 (v3)";
/// Sent for any request that arrives before a successful hello.
pub(crate) const NEEDS_HELLO: &str =
    "send hello with protocol 3 (v3) first; protocol 2 (v2) was removed";

pub(crate) fn hello_version(params: Option<&Value>) -> Result<u8, &'static str> {
    let params = params.filter(|value| !value.is_null());
    let protocol = match params {
        None => None,
        Some(Value::Object(map)) => map.get("protocol").filter(|value| !value.is_null()),
        _ => return Err("hello params must be an object"),
    };
    match protocol {
        Some(Value::Number(number)) if number.as_f64() == Some(3.0) => Ok(3),
        Some(Value::Number(number)) if number.as_f64() == Some(2.0) => Err(REMOVED_PROTOCOL_2),
        _ => Err(NEEDS_PROTOCOL_3),
    }
}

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

/// A snapshot builder that reads the live snapshot from the current core
/// generation over loopback. Returns `None` when no core is reachable, letting
/// the cache serve stale or the route report `starting`.
///
/// With a `status` cache (the v3 route of a serving listener), the snapshot's
/// `status` is the service's own native status rather than the one Core
/// computed (B12-8, `src/serve/http.ts` `status`). A status the cache cannot
/// yet give (still warming up, or its last refresh failed) leaves Core's value.
pub(crate) fn snapshot_build(
    core: Arc<super::core_child::CoreChild>,
    status: Option<Arc<pacer_status::cache::StatusCache>>,
) -> SnapshotBuild {
    Box::new(move || {
        let core = core.clone();
        let status = status.clone();
        Box::pin(async move {
            let mut body = fetch_core_snapshot(&core).await?;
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
    let Some((port, token)) = core.target().await else {
        pacer_foundation::core_off::note_skipped("snapshot (core parts)");
        return None;
    };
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
pub(super) async fn snapshot_route(state: &Listener, _ctx: &Ctx) -> axum::response::Response {
    let build = snapshot_build(
        Arc::clone(&state.core),
        Some(Arc::clone(&state.status_cache)),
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
        let build = snapshot_build(core, 3, Some(cache));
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
        let build = snapshot_build(core, 3, Some(cache));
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
