//! A turn's own `pag_` call to `assistant.tool` over HTTP (S6.A2).
//!
//! The front door classifies a `pag_` bearer as a task grant and refuses it on every path but this one
//! (`auth::classify`). Here the grant is checked against the caller-role table with the request's own parameters
//! before anything is read: a dead grant, a grant of another turn or a refused call never reaches a tool. A turn
//! whose tools this service opened runs natively; any other turn is the TypeScript core's until S6.A3.
use super::{Listener, auth, native_error, native_json, proxy};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use pacer_assistant_ops::assistant_ops::turn_tools;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};

pub(super) fn bearer(req: &Request<Body>) -> &str {
    req.headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
}

async fn forward_task_call(
    state: &Listener,
    parts: axum::http::request::Parts,
    bytes: axum::body::Bytes,
) -> Option<Response> {
    let target = state.core.target().await?;
    Some(
        proxy::forward(
            Request::from_parts(parts, Body::from(bytes)),
            target,
            auth::AuthKind::Task,
        )
        .await,
    )
}

pub(super) async fn call(state: &Listener, ctx: &Ctx, req: Request<Body>) -> Response {
    let token = bearer(&req).to_owned();
    let max = 256 * 1024;
    let (parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, max + 1).await {
        Ok(bytes) if bytes.len() <= max => bytes,
        _ => return native_error(CoreError::new(Code::TooLarge, "body exceeds 256 KiB")),
    };
    let Ok(params) = serde_json::from_slice::<Value>(&bytes) else {
        return native_error(CoreError::new(Code::InvalidInput, "body is not JSON"));
    };
    let at = ctx.at_now();
    let verdict = {
        let (at, token, params) = (at.clone(), token.clone(), params.clone());
        tokio::task::spawn_blocking(move || {
            let ports = crate::caller_role::StoreCaller {
                ctx: &at,
                cwd: std::path::PathBuf::new(),
            };
            crate::caller_role::http_grant_gate(
                &ports,
                &pacer_hooks::NoopGrant,
                &token,
                "assistant.tool",
                &params,
            )
        })
        .await
        .unwrap_or_else(|_| Some(Err(CoreError::new(Code::Internal, "grant check failed"))))
    };
    match verdict {
        // A dead, unknown or revoked grant: no core can answer it, so the door does (S5.3 finding 5).
        None => {
            if !state.core_off
                && let Some(response) = forward_task_call(state, parts, bytes).await
            {
                return response;
            }
            native_json(
                StatusCode::UNAUTHORIZED,
                CoreError::new(Code::NotAllowed, "Expired or revoked grant").body(),
            )
        }
        Some(Err(error)) => native_error(error),
        Some(Ok(())) => {
            let turn = params
                .get("turnId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if turn_tools::find(&at, turn).is_none() {
                if !state.core_off
                    && let Some(response) = forward_task_call(state, parts, bytes).await
                {
                    return response;
                }
                return native_error(CoreError::new(Code::NotAllowed, turn_tools::TURN_ENDED));
            }
            let mut caller = at;
            for var in [
                "PACER_ROLE",
                "PACER_WORK_GRANT",
                "PACER_RUN_GRANT",
                "PACER_ENFORCEMENT_TOKEN",
            ] {
                caller.env.remove(var);
            }
            caller.env.insert("PACER_ASSISTANT_GRANT".into(), token);
            match turn_tools::assistant_tool(&caller, params).await {
                Ok(result) => native_json(StatusCode::OK, json!({"result": result})),
                Err(error) => native_error(error),
            }
        }
    }
}
