//! Public listener authentication. Listener and core forwarding are wired separately.
pub mod app_assets;
pub mod app_codes;
pub mod app_pages;
#[cfg(test)]
#[path = "tests/app_pages.rs"]
mod app_pages_tests;
mod artifact_route;
mod assistant_loop;
#[cfg(feature = "test-seams")]
mod assistant_seam;
mod assistant_stream;
mod assistant_tool;
pub mod attachment_routes;
pub mod auth;
mod broker_loop;
mod canvas_preview;
mod canvas_report;
pub mod capture_routes;
mod certify_loop;
mod cleanup_loops;
pub use pacer_core_stdio::core_child;
pub mod discovery;
#[cfg(feature = "test-seams")]
mod discovery_link;
#[cfg(test)]
#[path = "tests/discovery.rs"]
mod discovery_tests;
mod events_sse;
#[cfg(test)]
#[path = "tests/events_sse.rs"]
mod events_sse_tests;
#[cfg(test)]
#[path = "tests/fallthrough.rs"]
mod fallthrough_tests;
pub mod heartbeat;
mod jobs_loop;
mod js_trim;
#[cfg(test)]
#[path = "tests/listener.rs"]
mod listener_tests;
mod log_sse;
#[cfg(test)]
#[path = "tests/log_sse.rs"]
mod log_sse_tests;
// The drain and the supervise loop run only in test-seams builds with the core off. S1.10 landed
// recovery and stop; the release registration waits for answer and review (S1.11) and a live run.
#[cfg(feature = "test-seams")]
mod drain_loop;
mod loops;
pub(crate) mod meta_routes;
#[cfg(test)]
#[path = "tests/meta_routes.rs"]
mod meta_routes_tests;
#[cfg(target_os = "macos")]
mod native_bootstrap;
#[cfg(target_os = "macos")]
pub mod native_bundle;
#[cfg(target_os = "macos")]
pub mod native_channel;
#[cfg(target_os = "macos")]
pub mod native_context;
#[cfg(target_os = "macos")]
mod native_helper;
#[cfg(target_os = "macos")]
mod native_helper_diagnostics;
pub mod native_host;
#[cfg(target_os = "macos")]
pub mod native_listener;
#[cfg(target_os = "macos")]
pub mod native_trust;
pub mod proxy;
mod pump_loop;
pub(crate) mod read_cache;
mod scoped;
mod session_ws;
#[cfg(test)]
#[path = "tests/session_ws.rs"]
mod session_ws_tests;
pub mod sessions;
mod status_loops;
mod terminal_loop;
mod undo_prune;
mod workflow_loop;

use crate::native::{call_native, service_registry};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, Registry},
};
use pacer_status::compute::StatusRuntime;
use serde_json::Value;
use std::{collections::HashMap, io, sync::Arc};
// Bun's HTTP listener joins Cookie fields with semicolon-space; Fetch joins
// other repeated fields with comma-space, in arrival order.
fn header_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    let values = headers.get_all(name);
    let mut iter = values.iter().peekable();
    iter.peek()?;
    let mut combined = Vec::new();
    for (index, value) in iter.enumerate() {
        if index > 0 {
            combined.extend_from_slice(if name.eq_ignore_ascii_case("cookie") {
                b"; "
            } else {
                b", "
            });
        }
        combined.extend_from_slice(value.as_bytes());
    }
    String::from_utf8(combined).ok()
}

struct Listener {
    core: Arc<core_child::CoreChild>,
    status: Arc<StatusRuntime>,
    /// The service-owned status cache `/v3/snapshot` takes its status from.
    status_cache: Arc<pacer_status::cache::StatusCache>,
    heartbeat: Arc<heartbeat::Heartbeat>,
    ctx: Ctx,
    port: u16,
    token: String,
    registry: Registry<'static>,
    scoped_work: bool,
    plugins: crate::native::plugins::Service,
    forward_log_follow: bool,
    forward_events: bool,
    /// Shared snapshot read cache for `/v3/snapshot` (stale-while-revalidate).
    snapshot: read_cache::ReadCache,
    forward_hello: bool,
    forward_snapshot: bool,
    forward_session_exchange: bool,
    /// `PACER_CORE=off`: no TypeScript core exists, so every hop to it answers `unavailable`.
    core_off: bool,
}
async fn forward_plugin_read(
    state: &Listener,
    parts: axum::http::request::Parts,
    bytes: axum::body::Bytes,
    auth: auth::AuthKind,
) -> Response {
    let Some(target) = state.core.target().await else {
        return proxy::unavailable(false);
    };
    proxy::forward(Request::from_parts(parts, Body::from(bytes)), target, auth).await
}

/// Whether this service has a LAN radio loop: not under `PACER_DISCOVERY=off`. The loop opens
/// nothing until the home's state says discovery is on; a home with no state file is on (ADR 0013),
/// so test sandboxes set `PACER_DISCOVERY=off`.
fn discovery_wanted(ctx: &Ctx) -> bool {
    ctx.env.get("PACER_DISCOVERY").map(String::as_str) != Some("off")
}

async fn handle(State(state): State<Arc<Listener>>, req: Request<Body>) -> Response {
    let path = req.uri().path().to_owned();
    let core_off = state.core_off;
    let mut response = route_request(State(state), req).await;
    if core_off {
        response = core_off_answer(&path, response).await;
    }
    response
}

/// Core-off: a response that stands for an unreachable core becomes the typed
/// `unavailable` error naming the operation and the slice that will own it.
async fn core_off_answer(path: &str, response: Response) -> Response {
    let op = path.strip_prefix("/v3/ops/");
    if response
        .extensions()
        .get::<proxy::CoreUnavailable>()
        .is_some()
    {
        let error = match op {
            Some(op) => crate::native::op_slice::unavailable(op),
            None => CoreError::new(
                Code::Unavailable,
                format!("{path} is not available in this build yet"),
            ),
        };
        pacer_foundation::core_off::note_skipped(op.unwrap_or(path));
        let mut answer = native_error(error);
        answer
            .headers_mut()
            .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
        return answer;
    }
    if response.status() != StatusCode::SERVICE_UNAVAILABLE {
        return response;
    }
    // A native handler whose bridge to the core found none answers 503 `unavailable` in its own
    // words; keep them and add the slice that will own the op.
    // A bridge notes its own attempt where it finds no core; an op outside the table is the one
    // case the edge cannot tell, so it prints the line itself rather than lose the skip.
    let Some(slice) = op.and_then(crate::native::op_slice::slice_of) else {
        pacer_foundation::core_off::note_skipped(op.unwrap_or(path));
        return response;
    };
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        let mut parts = parts;
        parts.headers.remove("content-length");
        return Response::from_parts(parts, Body::empty());
    };
    if let Ok(mut value) = serde_json::from_slice::<Value>(&bytes)
        && value["error"]["code"] == "unavailable"
        && value["error"]["data"]["slice"].is_null()
        && (value["error"]["data"].is_null() || value["error"]["data"].is_object())
    {
        // Add the slice beside whatever data the handler already gave; never replace it.
        if value["error"]["data"].is_null() {
            value["error"]["data"] = serde_json::json!({});
        }
        value["error"]["data"]["slice"] = serde_json::json!(slice);
        let mut answer = json_headers((parts.status, axum::Json(value)).into_response());
        for (name, header) in &parts.headers {
            if name != "content-type" && name != "content-length" {
                answer.headers_mut().insert(name, header.clone());
            }
        }
        return answer;
    }
    Response::from_parts(parts, Body::from(bytes))
}

async fn route_request(State(state): State<Arc<Listener>>, req: Request<Body>) -> Response {
    // Session expiry is checked against the time of this request, never the start-up time.
    let ctx = state.ctx.at_now();
    let auth = match auth::classify(&req, state.port, &state.token, &ctx) {
        auth::Decision::Health => return state.heartbeat.response(),
        auth::Decision::Reject(response) => {
            if let Some(page) = response.extensions().get::<auth::AppPage>() {
                return app_pages::app_page(page.message, page.status);
            }
            return response;
        }
        auth::Decision::AppAuth => {
            // `/app/auth` is the sign-in hop: redeem the one-time code and set a
            // session cookie from a same-origin page (src/serve/app-routes.ts:51-57).
            if req.method() != axum::http::Method::GET {
                return app_pages::app_page("Method not allowed.", StatusCode::METHOD_NOT_ALLOWED);
            }
            let code = req
                .uri()
                .query()
                .and_then(|query| {
                    form_urlencoded::parse(query.as_bytes())
                        .find(|(key, _)| key == "code")
                        .map(|(_, value)| value.into_owned())
                })
                .unwrap_or_default();
            return match app_codes::redeem(&ctx, &code) {
                Ok(true) => match sessions::create(&ctx) {
                    Ok(session) => app_pages::hop_page(&session),
                    Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                },
                Ok(false) => app_pages::app_page(
                    "This link has expired. Run `pacer open` again.",
                    StatusCode::FORBIDDEN,
                ),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
        }
        auth::Decision::Forward { auth } => auth,
    };
    // Core-on parity: TS owns canvas operations and preview state. Core-off serves natively.
    if auth == auth::AuthKind::Preview {
        if state.core_off {
            let method = req.method().as_str().to_owned();
            let path = req.uri().path().to_owned();
            let query = req.uri().query().unwrap_or_default().to_owned();
            return match tokio::task::spawn_blocking(move || {
                pacer_canvas::preview::handle(&ctx, &method, &path, &query, usize::MAX)
            })
            .await
            {
                Ok(reply) => canvas_preview::response(reply),
                Err(_) => canvas_preview::response(pacer_canvas::preview::empty(404)),
            };
        }
        let Some(target) = state.core.target().await else {
            return proxy::unavailable(false);
        };
        return proxy::forward(req, target, auth).await;
    }
    if artifact_route::ids(req.uri().path()).is_some() {
        if auth == auth::AuthKind::Task || state.scoped_work {
            return native_error(CoreError::new(
                Code::NotAllowed,
                "artifacts are not available to a scoped grant",
            ));
        }
        return artifact_route::handle(req, &ctx).await;
    }
    // Attachments are answered by the front door: the rows and files are shared
    // with the TypeScript store, so no Core generation is needed.
    if attachment_routes::is_attachment_path(req.uri().path()) {
        if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
            eprintln!("native http.attachments");
        }
        return attachment_routes::handle(req, &ctx).await;
    }
    // Desktop capture images are answered here too; a task or scoped grant never reaches them.
    if capture_routes::is_capture_path(req.uri().path()) {
        if auth == auth::AuthKind::Task || state.scoped_work {
            return native_error(CoreError::new(
                Code::NotAllowed,
                "desktop capture is not available to a scoped grant",
            ));
        }
        return capture_routes::handle(req, &ctx).await;
    }
    // Host effects have a native scoped refusal gate, including with Core off.
    // Never let a presented work bearer fall through to the owner's native context.
    if req.method() == axum::http::Method::POST
        && req
            .uri()
            .path()
            .strip_prefix("/v3/ops/")
            .is_some_and(pacer_config_ops::host_check_clean_setup_ops::needs_host_effects)
    {
        let mut caller = ctx.clone();
        if auth == auth::AuthKind::Task
            && let Some(token) = header_value(req.headers(), "authorization")
                .and_then(|v| v.strip_prefix("Bearer ").map(str::to_owned))
                .filter(|v| v.starts_with("pwg_"))
        {
            caller.env.insert("PACER_WORK_GRANT".into(), token);
        }
        if let Err(error) =
            pacer_config_ops::host_check_clean_setup_ops::authorize_host_caller(&caller)
        {
            return native_error(error);
        }
    }
    // Core-off, a scoped bearer's managed-dispatch ops are answered here (S1.14).
    if auth == auth::AuthKind::Task
        && pacer_foundation::core_off::is_off()
        && req.method() == axum::http::Method::POST
        && let Some(name) = req.uri().path().strip_prefix("/v3/ops/")
        && scoped::handles(name)
    {
        let name = name.to_owned();
        return scoped::handle(&state, req, ctx, &name).await;
    }
    if state.core_off && canvas_report::matches(req.uri().path()) {
        return canvas_report::handle(req, &ctx).await;
    }
    // The core remains authoritative for task grants and scoped work sessions.
    // A work grant calls plugin tools through the front door itself when the TypeScript core
    // is off: the registry that checks the grant lives here. Every other scoped credential
    // stays with the core.
    let plugin_grant_call = auth == auth::AuthKind::Task
        && pacer_foundation::core_off::is_off()
        && req
            .uri()
            .path()
            .strip_prefix("/v3/ops/")
            .is_some_and(crate::native::plugins::is_tool_op);
    if !state.scoped_work
        && (auth != auth::AuthKind::Task || plugin_grant_call)
        && req.method() == axum::http::Method::POST
        && let Some(name) = req.uri().path().strip_prefix("/v3/ops/")
        && let Some(op) = state.registry.get(name)
    {
        let mut ctx = ctx;
        if crate::native::plugins::is_tool_op(op.name) {
            // Who calls is decided here, from the transport, never from the request body or
            // the service's own environment.
            ctx.env.remove(pacer_plugin_registry::BEARER_ENV);
            if auth == auth::AuthKind::Task
                && let Some(bearer) = header_value(req.headers(), "authorization")
                    .and_then(|v| v.strip_prefix("Bearer ").map(str::to_owned))
            {
                ctx.env
                    .insert(pacer_plugin_registry::BEARER_ENV.into(), bearer);
            }
        }
        let ctx = if crate::native::msg_ops::is_msg_caller_op(op.name)
            || crate::native::plugins::is_tool_op(op.name)
            || op.name.starts_with("canvas.")
        {
            let human_session = auth == auth::AuthKind::Bearer
                && header_value(req.headers(), "x-pacer-session").is_some_and(|session| {
                    session.len() == 64
                        && session
                            .bytes()
                            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                        && sessions::check(&ctx, &session).unwrap_or(false)
                });
            crate::native::msg_ops::with_http_caller(
                ctx,
                auth == auth::AuthKind::Cookie,
                human_session,
            )
        } else {
            ctx
        };
        let max = 256 * 1024;
        if header_value(req.headers(), "content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .is_some_and(|n| n > max)
        {
            return native_error(CoreError::new(Code::TooLarge, "body exceeds 256 KiB"));
        }
        let (parts, body) = req.into_parts();
        let bytes = match axum::body::to_bytes(body, max + 1).await {
            Ok(bytes) if bytes.len() <= max => bytes,
            _ => return native_error(CoreError::new(Code::TooLarge, "body exceeds 256 KiB")),
        };
        let plugin = op.name.starts_with("plugin.");
        let decoded = if plugin {
            pacer_plugin_ops::json::parse_body(&bytes)
        } else {
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())
        };
        let params: Value = match decoded {
            Ok(params) => params,
            Err(error) if plugin && error == pacer_plugin_ops::json::NESTING_FALLBACK => {
                return forward_plugin_read(&state, parts, bytes, auth).await;
            }
            Err(_)
                if crate::native::dispatch_lifecycle_sync::forwards_undecodable_body(op.name)
                    || (crate::native::assistant_turn_sync::needs_bridge(op.name)
                        && !state.core_off) =>
            {
                let Some(target) = state.core.target().await else {
                    return proxy::unavailable(false);
                };
                return proxy::forward(Request::from_parts(parts, Body::from(bytes)), target, auth)
                    .await;
            }
            Err(_) => return native_error(CoreError::new(Code::InvalidInput, "body is not JSON")),
        };
        // The core off: wait, review and the attention actions are native (S1.11).
        if pacer_foundation::core_off::is_off() && crate::native::core_off_lifecycle(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            return match crate::native::core_off_lifecycle_call(&ctx.at_now(), op.name, params)
                .await
            {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        // The shared per-area forward decision: HTTP and stdio agree.
        if crate::native::forward::stays_forwarded(&ctx, op.name, &params) {
            let Some(target) = state.core.target().await else {
                return proxy::unavailable(false);
            };
            return proxy::forward(Request::from_parts(parts, Body::from(bytes)), target, auth)
                .await;
        }
        if crate::native::task_delegation_ops::is_delegation_op(op.name) {
            use crate::native::task_delegation_ops::Admission;
            let admitted = {
                let (c, n, p) = (ctx.clone(), op.name, params.clone());
                spawn_admit(c, n, p).await
            };
            let reply = match admitted {
                Ok(Admission::Core) => {
                    if let Some(result) =
                        crate::native::doctor_fix::core_off_reply(&ctx.at_now(), op.name, &params)
                            .await
                    {
                        crate::native::msg_write_sync::trace(op.name, None);
                        return match result {
                            Ok(result) => {
                                native_json(StatusCode::OK, serde_json::json!({"result":result}))
                            }
                            Err(error) => native_error(error),
                        };
                    }
                    let Some(target) = state.core.target().await else {
                        return proxy::unavailable(false);
                    };
                    return proxy::forward(
                        Request::from_parts(parts, Body::from(bytes)),
                        target,
                        auth,
                    )
                    .await;
                }
                Ok(Admission::Native(result)) => {
                    native_json(StatusCode::OK, serde_json::json!({"result":result}))
                }
                Err(error) => native_error(error),
            };
            crate::native::msg_write_sync::trace(op.name, None);
            return reply;
        }
        if crate::native::client_ops::is_client_op(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            return match crate::native::client_ops::call(&ctx.at_now(), op.name, params) {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if crate::native::msg_writes::uses_bridge(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            // With the core off a message's turn starts in process (S5.6).
            let mut native = pacer_message_turns::NativeBridge { ctx: ctx.clone() };
            let mut http = crate::native::msg_write_sync::HttpBridge {
                target: state.core.target().await,
                ctx: ctx.clone(),
            };
            let bridge: &mut dyn crate::native::msg_writes::Bridge = if state.core_off {
                &mut native
            } else {
                &mut http
            };
            return match crate::native::msg_writes::call(&ctx, op.name, params, bridge).await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error)
                    if error.message == crate::native::msg_writes::FORWARD_DUPLICATE_ANSWER =>
                {
                    let Some(target) = state.core.target().await else {
                        return proxy::unavailable(false);
                    };
                    proxy::forward(Request::from_parts(parts, Body::from(bytes)), target, auth)
                        .await
                }
                Err(error) => native_error(error),
            };
        }
        if crate::native::session_lifecycle_ops::uses_admission(op.name) {
            use crate::native::session_lifecycle_ops::{
                Admission, AdmitExtras, admit_with, bridge_request,
            };
            crate::native::msg_write_sync::trace(op.name, None);
            let hand_back_by = (op.name == "task.hand_back").then(|| {
                crate::native::task_send_ops::caller_identity(
                    &ctx,
                    header_value(&parts.headers, "x-pacer-client").as_deref(),
                    header_value(&parts.headers, "x-pacer-client-instance").as_deref(),
                )
            });
            let extras = AdmitExtras { hand_back_by };
            let result = match admit_with(&ctx, op.name, &params, &extras) {
                Ok(Admission::Native(reply)) => Ok(reply),
                Ok(Admission::Core) => {
                    let request = bridge_request(
                        op.name,
                        params,
                        header_value(&parts.headers, "x-pacer-client").as_deref(),
                        header_value(&parts.headers, "x-pacer-client-instance").as_deref(),
                    );
                    crate::native::core_bridge_sync::http(
                        state.core.target().await,
                        "session.lifecycle",
                        serde_json::json!({ "request": request }),
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            return match result {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        // An executor-backend turn still runs in the core until S6.A4; the turn engine answers the rest below.
        if crate::native::assistant_turn_sync::needs_bridge(op.name)
            && pacer_assistant_ops::assistant_ops::turn::bridges(&ctx, op.name, &params)
        {
            crate::native::msg_write_sync::trace(op.name, None);
            let mut bridge = crate::http_bridges::AssistantTurnHttpBridge {
                target: state.core.target().await,
            };
            let result =
                crate::native::assistant_turn_sync::call(&ctx, op.name, params, &mut bridge);
            return match result.await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if crate::native::task_send_ops::needs_task_send_bridge(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            let by = crate::native::task_send_ops::caller_identity(
                &ctx,
                header_value(&parts.headers, "x-pacer-client").as_deref(),
                header_value(&parts.headers, "x-pacer-client-instance").as_deref(),
            );
            let mut bridge = crate::http_bridges::TaskSendHttpBridge {
                ctx: ctx.clone(),
                target: state.core.target().await,
            };
            return match crate::native::task_send_ops::task_send(&ctx, params, by, &mut bridge)
                .await
            {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if crate::native::preview_ops::needs_dispatch_parts(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            let mut bridge = crate::native::preview_bridge::HttpBridge {
                ctx: ctx.clone(),
                status: Arc::clone(&state.status),
            };
            let result =
                crate::native::preview_ops::dispatch_preview(&ctx, op.name, params, &mut bridge);
            return match result.await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if crate::native::enforcement_ops::needs_dispatch_parts(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            if pacer_foundation::core_off::is_off() {
                let result = match op.name {
                    "dispatch.enforcement" => {
                        crate::native::enforcement_ops::dispatch_enforcement_native(&ctx, params)
                    }
                    _ => crate::native::enforcement_ops::dispatch_enforcement_denied_native(
                        &ctx, params,
                    ),
                };
                return match result.await {
                    Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                    Err(error) => native_error(error),
                };
            }
            let mut bridge = crate::native::dispatch_enforcement_sync::HttpBridge {
                target: state.core.target().await,
            };
            let result = match op.name {
                "dispatch.enforcement" => {
                    crate::native::enforcement_ops::dispatch_enforcement(&ctx, params, &mut bridge)
                }
                _ => crate::native::enforcement_ops::dispatch_enforcement_denied(
                    &ctx,
                    params,
                    &mut bridge,
                ),
            };
            return match result.await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if op.name == "setup.health" {
            return match pacer_setup::doctor_ops::native_health(&ctx, params, true).await {
                Ok(value) => native_json(StatusCode::OK, serde_json::json!({"result": value})),
                Err(error) => native_error(error),
            };
        }
        if op.name == "setup.check" {
            return match pacer_setup::facts::check(&ctx, params, true).await {
                Ok(value) => native_json(StatusCode::OK, serde_json::json!({"result": value})),
                Err(error) => native_error(error),
            };
        }
        if op.name == "host.terminal" {
            crate::native::msg_write_sync::trace(op.name, None);
            let result = crate::native::register::host::terminal(
                &ctx,
                params,
                auth == auth::AuthKind::Cookie,
            )
            .await;
            return match result {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if pacer_config_ops::setup_effects::uses_effects(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            let mut effects = crate::native::setup_effects_sync::HttpEffects {
                target: state.core.target().await,
            };
            let app = auth == auth::AuthKind::Cookie;
            let mut planner = crate::native::planner_effects::PlannerEffects {
                inner: &mut effects,
                ctx: ctx.clone(),
                status: Some(Arc::clone(&state.status)),
            };
            let result =
                pacer_config_ops::setup_effects::call(&ctx, op.name, params, app, &mut planner);
            return match result.await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if crate::native::install_apply_sync::uses_effects(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            let mut effects = crate::native::install_apply_sync::HttpEffects {
                target: state.core.target().await,
            };
            let result =
                crate::native::install_apply_sync::call(&ctx, op.name, params, &mut effects);
            return match result.await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if crate::native::agent_apply_sync::uses_effects(op.name) {
            crate::native::msg_write_sync::trace(op.name, None);
            let result = match crate::native::agent_apply_sync::native_effects(&ctx, &params) {
                Some(mut effects) => {
                    crate::native::agent_apply_sync::call(&ctx, op.name, params, &mut effects).await
                }
                None => {
                    let mut effects = crate::native::agent_apply_sync::HttpEffects {
                        target: state.core.target().await,
                    };
                    crate::native::agent_apply_sync::call(&ctx, op.name, params, &mut effects).await
                }
            };
            return match result {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        if op.name == "task.wait" {
            let Some(id) = params
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                return native_error(CoreError::new(
                    Code::InvalidInput,
                    "id: Invalid input: expected string, received undefined",
                ));
            };
            let core_target = state.core.target().await;
            match crate::native::task_wait_sync::http_probe(core_target.clone(), id).await {
                Ok(probe) if crate::native::task_wait_sync::task_wait_stays_forwarded(&probe) => {
                    let Some(target) = core_target else {
                        return proxy::unavailable(false);
                    };
                    return proxy::forward(
                        Request::from_parts(parts, Body::from(bytes)),
                        target,
                        auth,
                    )
                    .await;
                }
                Ok(_) => {}
                Err(error) => return native_error(error),
            }
        }
        let task_review_probe_cache = if op.name == "task.review" {
            if params
                .get("id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|id| id.is_empty())
            {
                return native_error(CoreError::new(
                    Code::InvalidInput,
                    "id: Invalid input: expected string, received undefined",
                ));
            };
            let core_target = state.core.target().await;
            match crate::native::task_review_sync::http_probe(core_target.clone(), &params).await {
                Ok(probe)
                    if crate::native::task_review_sync::task_review_stays_forwarded(&probe) =>
                {
                    let Some(target) = core_target else {
                        return proxy::unavailable(false);
                    };
                    return proxy::forward(
                        Request::from_parts(parts, Body::from(bytes)),
                        target,
                        auth,
                    )
                    .await;
                }
                Ok(probe) => Some(probe),
                Err(error) => return native_error(error),
            }
        } else {
            None
        };
        // The core off: stop is native, with no probe or effects bridge (R52). Only where the
        // supervise loop that carries a recorded stop out is registered (test-seams, until the
        // release flip).
        if op.name == "task.stop"
            && cfg!(feature = "test-seams")
            && pacer_foundation::core_off::is_off()
        {
            crate::native::msg_write_sync::trace(op.name, None);
            return match crate::native::task_stop_native(&ctx, params).await {
                Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
                Err(error) => native_error(error),
            };
        }
        let task_stop_probe_cache = if op.name == "task.stop" {
            let Some(id) = params
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                return native_error(CoreError::new(
                    Code::InvalidInput,
                    "id: Invalid input: expected string, received undefined",
                ));
            };
            let core_target = state.core.target().await;
            match crate::native::task_stop_sync::http_probe(core_target.clone(), id).await {
                Ok(probe) if crate::native::task_stop_sync::task_stop_stays_forwarded(&probe) => {
                    let Some(target) = core_target else {
                        return proxy::unavailable(false);
                    };
                    return proxy::forward(
                        Request::from_parts(parts, Body::from(bytes)),
                        target,
                        auth,
                    )
                    .await;
                }
                Ok(probe) => Some(probe),
                Err(error) => return native_error(error),
            }
        } else {
            None
        };
        let result = if op.name.starts_with("plugin.") {
            if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
                eprintln!("native {}", op.name);
            }
            // Reads, X3 mutations, and retired install share the HTTP plugin service.
            // Flag-on ProcessOwner (when present) starts children; Core supplies specs.
            let state = Arc::clone(&state);
            let name = op.name;
            match tokio::spawn(async move {
                let core = pacer_core_stdio::http_link(&state.core);
                state.plugins.call(&ctx, core, name, params).await
            })
            .await
            {
                Ok(result) => result,
                Err(e) => Err(CoreError::new(Code::Internal, e.to_string())),
            }
        } else {
            let mut request_ctx = ctx.clone();
            if op.name == "config.set" && auth == auth::AuthKind::Cookie {
                request_ctx
                    .env
                    .insert("PACER_TERMINAL_PRESETS_ONLY".into(), "1".into());
            }
            let endpoint_sync = state.core.target().await.map(|target| {
                Box::pin(crate::native::config_sync::http(Some(target), op.name))
                    as pacer_foundation::api::OpFuture<'_>
            });
            let broker_sync = if crate::native::needs_usage_broker(op.name) {
                let broker_params = crate::native::usage_broker_params(op.name, &params);
                Some(Box::pin(crate::native::status_runtime::broker_parts(
                    &state.status,
                    ctx.clone(),
                    broker_params,
                )) as pacer_foundation::api::OpFuture<'_>)
            } else {
                None
            };
            let session_sync = None;
            let task_read_sync = None;
            let snapshot_sync = if crate::native::needs_snapshot_bridge(op.name) {
                state.core.target().await.map(|target| {
                    let parts = Box::pin(crate::native::snapshot_sync::http(Some(target)))
                        as pacer_foundation::api::OpFuture<'_>;
                    crate::native::status_runtime::with_native_status(
                        &state.status,
                        ctx.clone(),
                        parts,
                    )
                })
            } else {
                None
            };
            let core_bridge_sync = if crate::native::needs_core_bridge(op.name) {
                match crate::native::p8_bridge_ops::bridge_params(op.name, &params) {
                    Ok(mut bridge_params) => {
                        if op.name == "setup.check"
                            && let serde_json::Value::Object(map) = &mut bridge_params
                        {
                            map.insert("snapshotProbe".into(), serde_json::json!(false));
                        }
                        if crate::native::setup_doctor_sync::routes(op.name) {
                            bridge_params =
                                crate::native::setup_doctor_sync::serve_body(bridge_params);
                        }
                        let op_name = op.name.to_owned();
                        state.core.target().await.map(|target| {
                            let bridge_params = bridge_params.clone();
                            Box::pin(async move {
                                crate::native::core_bridge_sync::http(
                                    Some(target),
                                    &op_name,
                                    bridge_params,
                                )
                                .await
                            }) as pacer_foundation::api::OpFuture<'_>
                        })
                    }
                    Err(error) => return native_error(error),
                }
            } else if crate::native::needs_account_list_bridge(op.name) {
                Some(Box::pin(crate::native::status_runtime::account_list_parts(
                    &state.status,
                    ctx.clone(),
                )) as pacer_foundation::api::OpFuture<'_>)
            } else {
                None
            };
            let task_stop_effects = if task_stop_probe_cache.is_some() {
                let id = params
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let before = task_stop_probe_cache
                    .as_ref()
                    .and_then(|probe| probe.get("beforeState"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                state.core.target().await.map(|target| {
                    let id = id.clone();
                    let before = before.clone();
                    Box::pin(async move {
                        crate::native::task_stop_sync::http_effects(
                            Some(target),
                            &id,
                            before.as_deref(),
                        )
                        .await
                    }) as pacer_foundation::api::OpFuture<'_>
                })
            } else {
                None
            };
            let task_review_effects = if task_review_probe_cache.is_some() {
                let id = params
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let verdict = params
                    .get("verdict")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let kind = params
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                let note = params
                    .get("note")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                state.core.target().await.map(|target| {
                    let id = id.clone();
                    let verdict = verdict.clone();
                    let kind = kind.clone();
                    let note = note.clone();
                    Box::pin(async move {
                        crate::native::task_review_sync::http_effects(
                            Some(target),
                            &id,
                            &verdict,
                            kind.as_deref(),
                            note.as_deref(),
                        )
                        .await
                    }) as pacer_foundation::api::OpFuture<'_>
                })
            } else {
                None
            };
            call_native(
                &request_ctx,
                op,
                params,
                None,
                endpoint_sync,
                broker_sync,
                session_sync,
                task_read_sync,
                snapshot_sync,
                None,
                core_bridge_sync,
                task_stop_probe_cache,
                task_stop_effects,
                task_review_probe_cache,
                task_review_effects,
            )
            .await
        };
        if plugin
            && crate::native::plugins::is_read(op.name)
            && result.as_ref().is_err_and(|error| {
                error.code == Code::Unavailable
                    && error.message == pacer_plugin_ops::json::NESTING_FALLBACK
            })
        {
            // Read envelopes may be replayed safely against the TS reference.
            // Mutations must not replay after a native prepare/effect path.
            return forward_plugin_read(&state, parts, bytes, auth).await;
        }
        return match result {
            Ok(result) if plugin => {
                plugin_json(StatusCode::OK, serde_json::json!({"result":result}))
            }
            Err(error) if plugin => plugin_json(
                StatusCode::from_u16(error.http_status())
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                error.body(),
            ),
            Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result":result})),
            Err(error) => native_error(error),
        };
    }
    if !state.scoped_work
        && !state.forward_log_follow
        && auth != auth::AuthKind::Task
        && req.uri().path().starts_with("/v3/tasks/")
        && req.uri().path().ends_with("/log")
        && req.uri().query().is_some_and(|query| {
            form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "follow")
                .is_some_and(|(_, value)| value == "1")
        })
    {
        if req.method() != axum::http::Method::GET {
            return native_json(
                StatusCode::METHOD_NOT_ALLOWED,
                CoreError::new(Code::InvalidInput, "method not allowed").body(),
            );
        }
        if let Some(id) = req
            .uri()
            .path()
            .strip_prefix("/v3/tasks/")
            .and_then(|p| p.strip_suffix("/log"))
            && !id.contains('/')
            && !id.is_empty()
        {
            if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
                eprintln!("native http.task_log_follow");
            }
            return log_sse::follow(ctx, id.to_owned(), state.core.clone()).await;
        }
    }
    let path = req.uri().path();
    if !state.scoped_work
        && !state.forward_events
        && auth != auth::AuthKind::Task
        && path == "/v3/events"
    {
        if req.method() != axum::http::Method::GET {
            return native_json(
                StatusCode::METHOD_NOT_ALLOWED,
                CoreError::new(Code::InvalidInput, "method not allowed").body(),
            );
        }
        let last_event_id = header_value(req.headers(), "last-event-id");
        let since = req.uri().query().and_then(|query| {
            form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "since")
                .map(|(_, value)| value.into_owned())
        });
        if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
            eprintln!("native http.events");
        }
        return events_sse::stream(ctx, last_event_id.as_deref(), since.as_deref(), 250).await;
    }
    match path {
        "/v3/hello"
            if !state.scoped_work && !state.forward_hello && auth != auth::AuthKind::Task =>
        {
            if req.method() != axum::http::Method::GET {
                return native_json(
                    StatusCode::METHOD_NOT_ALLOWED,
                    CoreError::new(Code::InvalidInput, "method not allowed").body(),
                );
            }
            if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
                eprintln!("native http.hello");
            }
            return meta_routes::hello_route(&state, req, auth).await;
        }
        "/v3/snapshot"
            if !state.scoped_work && !state.forward_snapshot && auth != auth::AuthKind::Task =>
        {
            if req.method() != axum::http::Method::GET {
                return native_json(
                    StatusCode::METHOD_NOT_ALLOWED,
                    CoreError::new(Code::InvalidInput, "method not allowed").body(),
                );
            }
            if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
                eprintln!("native http.snapshot");
            }
            return meta_routes::snapshot_route(&state, &ctx).await;
        }
        // A work-grant scoped serve refuses everything but ops in Core
        // (src/api/http.ts handleV2), so these native routes stand down.
        "/v3/session/exchange"
            if !state.scoped_work
                && !state.forward_session_exchange
                && auth != auth::AuthKind::Task =>
        {
            if req.method() != axum::http::Method::POST {
                return native_json(
                    StatusCode::METHOD_NOT_ALLOWED,
                    CoreError::new(Code::InvalidInput, "method not allowed").body(),
                );
            }
            if std::env::var("PACER_DEBUG_NATIVE").as_deref() == Ok("1") {
                eprintln!("native http.session_exchange");
            }
            return meta_routes::session_exchange(&ctx);
        }
        _ => {}
    }
    // Protocol 2 was removed (S8.2): every method and path under /v2 is a 404 naming v3.
    if path == "/v2" || path.starts_with("/v2/") {
        let mut response = native_json(
            StatusCode::NOT_FOUND,
            serde_json::json!({"error":{"code":"unknown_op","message":"protocol 2 was removed; use /v3"}}),
        );
        response
            .headers_mut()
            .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
        return response;
    }
    if let Some(response) = app_assets::route(&req) {
        return response;
    }
    let route_path = req.uri().path().to_owned();
    if let Some(route) = session_ws::route(&route_path) {
        return session_ws::upgrade(ctx, req, auth, route).await;
    }
    // A turn's own `pag_` call to `assistant.tool` is checked with its parameters before any read (S6.A2).
    if auth == auth::AuthKind::Task
        && path == "/v3/ops/assistant.tool"
        && req.method() == axum::http::Method::POST
        && assistant_tool::bearer(&req).starts_with("pag_")
    {
        return assistant_tool::call(&state, &ctx, req).await;
    }
    // The front door answers every remaining path natively. The routes Core still owns (`still_core_route`),
    // Core-owned task/scoped grants and the documented PACER_FORWARD_OPS
    // escape hatches still reach Core. The escape-hatch decisions stay with
    // the native handlers above; this is only their final hop.
    // `client.*` belongs to the person's own front door: a scoped grant is refused here, never forwarded.
    // The refusal comes after the grant is known to be live: a dead or unknown bearer is a 401
    // (S5.3 finding 5), answered here when no core can, else left to the core.
    if auth == auth::AuthKind::Task && path.starts_with("/v3/ops/") {
        let bearer = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("")
            .to_owned();
        let at = ctx.at_now();
        let op = path["/v3/ops/".len()..].to_owned();
        // Liveness and the `client.*` refusal only (the op-level table over HTTP is S1.14).
        let verdict = {
            let (op, bearer) = (op.clone(), bearer.clone());
            tokio::task::spawn_blocking(move || {
                let ports = crate::caller_role::StoreCaller {
                    ctx: &at,
                    cwd: std::path::PathBuf::new(),
                };
                crate::caller_role::http_grant_gate(
                    &ports,
                    &pacer_hooks::NoopGrant,
                    &bearer,
                    &op,
                    &Value::Null,
                )
            })
            .await
            .unwrap_or_else(|_| Some(Err(CoreError::new(Code::Internal, "grant check failed"))))
        };
        match verdict {
            None if pacer_foundation::core_off::is_off() => {
                return native_json(
                    StatusCode::UNAUTHORIZED,
                    CoreError::new(Code::NotAllowed, "Expired or revoked grant").body(),
                );
            }
            Some(Err(error)) if op.starts_with("client.") => return native_error(error),
            _ => {}
        }
    }
    if state.scoped_work && path.starts_with("/v3/ops/client.") {
        return native_error(CoreError::new(
            Code::NotAllowed,
            "client operations are not available to a scoped grant",
        ));
    }
    if (auth == auth::AuthKind::Task || state.scoped_work)
        && path.starts_with("/v3/ops/desktop.capture.")
    {
        return native_error(CoreError::new(
            Code::NotAllowed,
            "desktop capture is not available to a scoped grant",
        ));
    }
    // A turn this process runs streams from here; with the core off every turn stream is answered here.
    if is_assistant_stream(path)
        && auth != auth::AuthKind::Task
        && !state.scoped_work
        && let Some(turn_id) = stream_turn(path)
        && (state.core_off || pacer_assistant_ops::assistant_ops::engine::is_live(turn_id))
    {
        if req.method() != axum::http::Method::GET {
            return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        }
        return assistant_stream::response(turn_id);
    }
    if still_core_route(path)
        || auth == auth::AuthKind::Task
        || state.scoped_work
        || forward_escape(&state, &req, path)
    {
        let Some(target) = state.core.target().await else {
            return proxy::unavailable(path.starts_with("/app/"));
        };
        return proxy::forward(req, target, auth).await;
    }
    if path.starts_with("/v3/") {
        // src/api/http.ts:94 answers a non-GET that reached no op route with
        // 405 invalid_input before the GET-only routes and the final 404.
        if req.method() != axum::http::Method::GET {
            let mut response = native_json(
                StatusCode::METHOD_NOT_ALLOWED,
                serde_json::json!({"error":{"code":"invalid_input","message":"method not allowed"}}),
            );
            response
                .headers_mut()
                .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
            return response;
        }
        // src/api/http.ts final branch: errorResponse({ code: "unknown_op",
        // message: "not found" }); src/serve/http.ts sets X-Pacer on every
        // versioned reply, including its errors.
        let mut response = native_json(
            StatusCode::NOT_FOUND,
            serde_json::json!({"error":{"code":"unknown_op","message":"not found"}}),
        );
        response
            .headers_mut()
            .insert("x-pacer", axum::http::HeaderValue::from_static("1"));
        return response;
    }
    // src/serve/http.ts final fallback for paths outside the versioned families.
    if path == "/state" || path.starts_with("/console/") {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    }
    if req.method() != axum::http::Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
    }
    (StatusCode::NOT_FOUND, "not found\n").into_response()
}
/// Protocol 3 routes that have no native handler yet. Until each one is ported
/// its requests keep the forwarding hop, so answering "not found" here would
/// break them: operations the registry does not answer (not native, or named in
/// PACER_FORWARD_OPS), the assistant stream, remaining run routes and canvas layout reports
/// (src/serve/canvas-report.ts). A prefix is enough: Core answers a path that
/// matches none of its routes with the same `unknown_op` 404.
fn still_core_route(path: &str) -> bool {
    is_assistant_stream(path)
        || path.starts_with("/v3/ops/")
        || path.starts_with("/v3/runs/")
        || path.starts_with("/v3/canvas/report/")
}
/// Native assistant turn stream path, with `[A-Za-z0-9_-]{1,128}` for the turn id.
fn is_assistant_stream(path: &str) -> bool {
    let rest = path.strip_prefix("/v3/assistant/turns/");
    rest.is_some_and(|rest| {
        let Some((id, suffix)) = rest.split_once("/stream") else {
            return false;
        };
        suffix.is_empty()
            && (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}
/// The turn id of an assistant stream path.
fn stream_turn(path: &str) -> Option<&str> {
    path.strip_prefix("/v3/assistant/turns/")?
        .strip_suffix("/stream")
}
/// The `PACER_FORWARD_OPS=http.events` and `http.task_log_follow` escapes skip
/// their native handlers above; keep their final hop to Core intact.
fn forward_escape(state: &Listener, req: &Request<Body>, path: &str) -> bool {
    if state.forward_events && path == "/v3/events" {
        return true;
    }
    if (state.forward_hello && path == "/v3/hello")
        || (state.forward_snapshot && path == "/v3/snapshot")
        || (state.forward_session_exchange && path == "/v3/session/exchange")
    {
        return true;
    }
    state.forward_log_follow
        && path.starts_with("/v3/tasks/")
        && path.ends_with("/log")
        && req.uri().query().is_some_and(|query| {
            form_urlencoded::parse(query.as_bytes())
                .any(|(key, value)| key == "follow" && value == "1")
        })
}

/// A hold or release must be visible to the next snapshot read, so a mode
/// change rebuilds the shared snapshot cache once the op has taken effect
/// (mirrors `http.ts:798-800`). Runs for both native and core-forwarded
/// mode ops.
async fn refresh_after_mode(State(state): State<Arc<Listener>>, req: Request<Body>) -> Response {
    let post = req.method() == axum::http::Method::POST;
    let response = handle(State(Arc::clone(&state)), req).await;
    // As TypeScript: only a successful POST refreshes, and the reply waits for
    // the rebuild so the very next snapshot read already shows the change.
    if post && response.status().is_success() {
        let build = meta_routes::snapshot_build(
            Arc::clone(&state.core),
            Some(Arc::clone(&state.status_cache)),
        );
        let _ = state.snapshot.refresh_after_pending(build).await;
    }
    response
}
fn native_error(error: CoreError) -> Response {
    let status =
        StatusCode::from_u16(error.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    native_json(status, error.body())
}
fn plugin_json(status: StatusCode, body: Value) -> Response {
    json_headers((status, pacer_plugin_ops::settings::js_json(&body)).into_response())
}
fn native_json(status: StatusCode, body: Value) -> Response {
    json_headers((status, axum::Json(body)).into_response())
}
fn json_headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("application/json;charset=utf-8"),
    );
    response
}
async fn shutdown_signal() {
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term => {} }
}
/// `core` is the TypeScript core's argv, or `None` for core-off (`PACER_CORE=off`).
pub async fn run_serve(
    core: Option<Vec<String>>,
    mut env: HashMap<String, String>,
    port: u16,
    _version: &str,
    _argv: Vec<String>,
) -> io::Result<()> {
    let mut ctx = Ctx::from_env();
    let scoped_work = env.contains_key("PACER_WORK_GRANT");
    let core_off = core.is_none();
    pacer_foundation::core_off::set_off(core_off);
    let forward = env
        .get("PACER_FORWARD_OPS")
        .map(String::as_str)
        .unwrap_or("");
    let forward = if core_off {
        if !forward.is_empty() {
            eprintln!("pacer: PACER_FORWARD_OPS is ignored when PACER_CORE=off");
        }
        ""
    } else {
        forward
    };
    if !forward.is_empty() {
        eprintln!("pacer: PACER_FORWARD_OPS={forward}");
    }
    let registry = service_registry(if scoped_work { "*" } else { forward });
    let forward_log_follow = forward.split(',').any(|name| {
        js_trim::js_trim(name) == "*" || js_trim::js_trim(name) == "http.task_log_follow"
    });
    let forward_events = forward
        .split(',')
        .any(|name| js_trim::js_trim(name) == "*" || js_trim::js_trim(name) == "http.events");
    let forward_hello = forward
        .split(',')
        .any(|name| js_trim::js_trim(name) == "*" || js_trim::js_trim(name) == "http.hello");
    let forward_snapshot = forward
        .split(',')
        .any(|name| js_trim::js_trim(name) == "*" || js_trim::js_trim(name) == "http.snapshot");
    let forward_session_exchange = forward.split(',').any(|name| {
        js_trim::js_trim(name) == "*" || js_trim::js_trim(name) == "http.session_exchange"
    });
    let token = auth::ensure_token(&ctx)?;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let port = listener.local_addr()?.port();
    // Core-off, this process owns tasks.db (design §3.3): the writer, the
    // readers and the one-time JSON import run here, before any request. A
    // store that cannot open (an I/O error during the import, or a database
    // that needs the explicit recovery) stops the start: serving without the
    // owner would answer from short-lived stores that fail the same way.
    let _task_store = if core_off {
        let home = ctx.pacer_home.clone();
        let owner = tokio::task::spawn_blocking(move || pacer_store::StoreOwner::install(home))
            .await
            .map_err(io::Error::other)?
            .map_err(|error| io::Error::other(format!("task store: {error}")))?;
        Some(owner)
    } else {
        None
    };
    // An interrupted agent-connect transaction rolls back and expired undo snapshots go, before
    // any request. Best effort: a busy lock means a connect is in flight and does the same.
    // Compiled-in planners own their transaction in both core modes.
    {
        let ctx = ctx.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let registry = pacer_planners::registry();
            if let Ok(engine) = pacer_agent_connect::ops::engine(&ctx, &registry)
                && let Err(error) = engine.startup(ctx.now.floor() as i64)
                && !error.message.contains("lock is busy")
            {
                eprintln!(
                    "pacer: agent-connect startup recovery skipped: {}",
                    error.message
                );
            }
        })
        .await;
    }
    // The internal HTTP listener binds independently. Its desktop integration
    // still needs the actual public port, including explicit/ephemeral binds.
    env.insert("PACER_PORT".into(), port.to_string());
    // Flag-on P4d-1/P4d-4 path: claim ProcessOwner + reverse bridge before Core
    // spawn so the child inherits PACER_HOST_SOCKET and HTTP plugin RPC can use
    // the same owner. Default (flags unset) is a no-op.
    let native_host = native_host::maybe_start(&ctx.pacer_home, &mut env).await?;
    let plugin_registry = core_off.then(|| {
        let gate = crate::native::plugin_gate_exe();
        if gate.is_none() {
            // Fail closed: without the S1.4 start gate no plugin is started.
            eprintln!(
                "pacer: plugins will not start: this binary is not named pacer, so the start gate (_attempt-exec) is unavailable"
            );
        }
        let mut cfg = pacer_plugin_registry::HostConfig::from_ctx(&ctx, gate, true);
        cfg.require_gate = true;
        // A test-seams build lets scenarios issue a call's resources through a file.
        #[cfg(feature = "test-seams")]
        let host = pacer_plugin_registry::Host::with_seams(
            cfg,
            std::sync::Arc::new(pacer_plugin_registry::FileSealer::new(&ctx.pacer_home)),
            std::sync::Arc::new(pacer_plugin_registry::Silent),
        );
        #[cfg(not(feature = "test-seams"))]
        let host = pacer_plugin_registry::Host::serving(cfg);
        host.set_observations(std::sync::Arc::new(
            crate::plugin_observations::ServiceObservations,
        ));
        host
    });
    // Policy plugins answer the admission gate while this service runs (S2.13).
    let _policy_provider = plugin_registry
        .as_ref()
        .map(pacer_plugin_registry::policy::register);
    if let Some(host) = &plugin_registry {
        pacer_canvas::check::bind(&ctx, host);
    }
    // Run operations here answer HTTP callers: no caller directory to resolve a path against.
    pacer_workflow_run::mark_service_process();
    if let Some(registry) = &plugin_registry {
        // The run start gate reads live plugin state from the serving registry (S6.W2).
        pacer_workflow_run::install_plugin_host(registry.clone());
    }
    let plugins = match (&plugin_registry, &native_host) {
        (Some(registry), _) => crate::native::plugins::Service::with_registry(registry.clone()),
        (None, Some(host)) => crate::native::plugins::Service::with_native_owner(host.owner()),
        (None, None) => crate::native::plugins::Service::default(),
    };
    // Native operations and the core must observe the same configuration environment.
    ctx.env = env.clone();
    // Runtime environment cannot turn a generic front door into a native owner.
    env.remove("PACER_INTERNAL_NATIVE_BOOTSTRAP");
    // The owner's credential reaches the Core child alone, on its stdin.
    let owner_key = native_host.as_ref().map(native_host::Guard::owner_key);
    #[cfg(not(feature = "core"))]
    let _ = &owner_key;
    #[cfg(target_os = "macos")]
    let native = match &core {
        Some(argv) => {
            native_context::NativeContext::prepare(&ctx.pacer_home, port, argv, _version, &_argv)?
        }
        None => None,
    };
    #[cfg(target_os = "macos")]
    let _native_socket_watch = native.as_ref().map(|native| native.spawn_socket_watch());
    // With the core off the service answers the desktop's and the helper's control socket
    // itself and runs native desktop updates (S4.12, S4.11).
    #[cfg(target_os = "macos")]
    let _native_channel = if core_off {
        native_channel::start(&ctx, port, _version)
    } else {
        None
    };
    if std::env::var("PACER_SERVE_ANNOUNCE").as_deref() == Ok("1") {
        println!("{}", serde_json::json!({"port":port}));
    }
    pacer_core_stdio::core_process::record_serve(&env);
    let core = Arc::new(match core {
        None => core_child::CoreChild::off(),
        #[cfg(feature = "core")]
        Some(argv) => {
            #[cfg(target_os = "macos")]
            let child = match &native {
                Some(native) => {
                    core_child::CoreChild::spawn_native(argv, env, owner_key, native.clone())
                }
                None => core_child::CoreChild::spawn(argv, env, owner_key),
            };
            #[cfg(not(target_os = "macos"))]
            let child = core_child::CoreChild::spawn(argv, env, owner_key);
            child
        }
        // A build without the core feature has nothing to start.
        #[cfg(not(feature = "core"))]
        Some(_) => core_child::CoreChild::off(),
    });
    if let Some(host) = &native_host {
        let core = core.clone();
        let link = move || {
            let core = core.clone();
            async move { pacer_core_stdio::http_link(&core).await }
        };
        tokio::spawn(crate::native::plugins::deliver_crashes(
            host.crash_reports(),
            link.clone(),
        ));
        tokio::spawn(crate::native::plugins::deliver_door_requests(
            host.door_requests(),
            link,
        ));
    }
    let status = crate::native::status_runtime::serve_runtime(core.clone());
    // `pacer serve` reads the login environment at start-up (src/cli.ts:931) so
    // status can use the login PATH without waiting on a shell.
    crate::native::status_runtime::warm_login(&status, &ctx);
    // One service-owned status cache: the `status` loop refreshes it every 60 s,
    // and the snapshot read cache takes status from it rather than from Core.
    let status_cache = crate::native::status_runtime::status_cache(&status, &ctx);
    let beats = Arc::new(heartbeat::Heartbeat::new());
    // Pair is handed to the plugins the core's registry holds, until the plugin owner is native.
    if let Some(handler) = crate::native::pairing::installed(core_off, || {
        crate::native::pairing::CorePairing::new(ctx.clone(), core.clone())
    }) {
        pacer_discovery_ops::handover::set_pairing_handler(Some(handler));
    }
    // The LAN radio is a loop on that scheduler.
    let radio = discovery_wanted(&ctx).then(|| {
        discovery::Radio::new(
            ctx.clone(),
            _version,
            discovery::system_opener(),
            tokio::runtime::Handle::current(),
        )
    });
    // The one scheduler for background loops (pacer-runtime): it takes run/runtime.lock, so a
    // second serve on this home runs none. Health shows in /health and service.status.
    let status_parts = status_loops::StatusParts {
        runtime: status.clone(),
        cache: status_cache.clone(),
        ctx: ctx.clone(),
        handle: tokio::runtime::Handle::current(),
    };
    #[allow(unused_mut)]
    let mut service_loops: Vec<Arc<dyn pacer_runtime::Loop>> = radio
        .iter()
        .map(|r| r.clone() as Arc<dyn pacer_runtime::Loop>)
        .collect();
    if core_off {
        // With the TypeScript core running it keeps its own sweep and retention timers.
        service_loops.extend(cleanup_loops::loops(&ctx));
        // Core-on, the TypeScript service certifies.
        service_loops.push(Arc::new(certify_loop::CertifyLoop(status_parts.clone())));
        // The workflow engine: with the core running, the TypeScript service owns every run.
        service_loops.push(Arc::new(workflow_loop::WorkflowLoop::new(&ctx)));
    }
    #[cfg(feature = "test-seams")]
    if core_off {
        let (drain, supervise) = drain_loop::loops(&ctx, status_parts.clone());
        service_loops.push(drain);
        service_loops.extend(supervise);
    }
    let loops = loops::start(&ctx, core_off, service_loops, Some(status_parts));
    if core_off {
        // S5.6 crash safety: the turns a crash between a message's insert and its turn start
        // left behind start now. Every delivery is idempotent, so a turn already queued or
        // running is left alone. (S5.7's broker repeats this on its tick.)
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            for (to, delivery) in pacer_message_turns::recover(&ctx.at_now()) {
                if delivery["delivery"] == "turn_started" {
                    eprintln!("pacer: pending messages for {to} started their turn");
                }
            }
        });
    }
    beats.attach_runtime(loops.clone());
    let probe = if core_off {
        // No core to probe: the service itself is the only thing health can speak for.
        tokio::spawn(heartbeat::run_off(beats.clone()))
    } else {
        tokio::spawn(heartbeat::run(core.clone(), beats.clone()))
    };
    // The assistant's turn engine answers with the service's own reads (S6.A3).
    pacer_assistant_ops::assistant_ops::engine::install(
        pacer_assistant_ops::assistant_ops::engine::Runtime::new(Arc::new(
            crate::native::assistant_reads::ServeReads {
                core: Some(core.clone()),
                status: status.clone(),
            },
        )),
    );
    #[cfg(feature = "test-seams")]
    assistant_seam::start(&ctx, core.clone(), status.clone());
    let state = Arc::new(Listener {
        core,
        status,
        status_cache: status_cache.clone(),
        heartbeat: beats,
        ctx,
        port,
        token,
        registry,
        scoped_work,
        plugins,
        forward_log_follow,
        forward_events,
        snapshot: read_cache::ReadCache::new(),
        forward_hello,
        forward_snapshot,
        forward_session_exchange,
        core_off,
    });
    let app = Router::new()
        .route("/v3/ops/mode.hold", any(refresh_after_mode))
        .route("/v3/ops/mode.release", any(refresh_after_mode))
        .fallback(any(handle))
        .with_state(state.clone());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = stopped.await;
        })
        .await
    });
    // Start the 60 s status refresher once the listener is up. The first tick
    // is immediate, so a cold reader either waits up to 300 ms or answers
    // "starting" rather than holding the request open.
    // The 60 s status refresh is the `status` loop (pacer-runtime), registered with the others.
    // Workflows plugins contribute (S6.W10): synced once the listener is up, never on the
    // start-up path. Every failure is a line in the plugin's log; none reaches the service.
    let workflow_sync = plugin_registry.clone().map(|host| {
        let ctx = state.ctx.clone();
        tokio::spawn(async move { pacer_workflow::plugins::sync_all(&ctx, &host).await })
    });
    #[cfg(target_os = "macos")]
    let native_shutdown = async {
        match &native {
            Some(native) => native.shutdown_requested().await,
            None => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(target_os = "macos"))]
    let native_shutdown = std::future::pending::<()>();
    tokio::select! { _ = shutdown_signal() => {}, _ = native_shutdown => {} }
    // Waiting `msg.wait` calls answer `unavailable` now, and get a moment to be written.
    crate::native::msg_writes::begin_shutdown();
    let _ = stop.send(());
    let mut server = server;
    if tokio::time::timeout(std::time::Duration::from_millis(750), &mut server)
        .await
        .is_err()
    {
        // Stop long-lived SSE/WebSocket connections as well as accepting new ones.
        server.abort();
        let _ = server.await;
    }
    pacer_assistant_ops::assistant_ops::engine::shutdown(std::time::Duration::from_secs(3)).await;
    // Loops stop phase by phase within 5 s; agents they launched keep running.
    loops.shutdown().await;
    if let Some(sync) = &workflow_sync {
        sync.abort();
    }
    state.plugins.abort_workflow_tasks();
    probe.abort();
    // Withdraw the advert with goodbye packets before the core stops.
    pacer_discovery_ops::handover::set_pairing_handler(None);
    if let Some(radio) = &radio {
        radio.stop().await;
    }
    state.core.shutdown().await;
    if let Some(registry) = &plugin_registry {
        registry.shutdown().await;
    }
    if let Some(native_host) = native_host {
        native_host.shutdown().await;
    }
    Ok(())
}
pub fn run_serve_blocking(
    core: Option<Vec<String>>,
    env: HashMap<String, String>,
    port: u16,
    version: &str,
    argv: Vec<String>,
) -> i32 {
    // Loop ticks run on the blocking pool, capped so a stuck loop cannot grow it without bound.
    // A tick abandoned at shutdown must not hold the process: the pool gets a short grace.
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(32)
        .build()
        .and_then(|runtime| {
            let result = runtime.block_on(run_serve(core, env, port, version, argv));
            runtime.shutdown_timeout(std::time::Duration::from_millis(500));
            result
        });
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("pacer: serve: {error}");
            native_host::exit_code(&error)
        }
    }
}

#[allow(clippy::result_large_err)]
async fn spawn_admit(
    ctx: Ctx,
    op: &'static str,
    params: Value,
) -> Result<crate::native::task_delegation_ops::Admission, CoreError> {
    tokio::task::spawn_blocking(move || crate::native::workflow_steps::admit(&ctx, op, &params))
        .await
        .unwrap_or_else(|e| Err(CoreError::new(Code::Internal, e.to_string())))
}
