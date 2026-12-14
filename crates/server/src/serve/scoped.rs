//! A scoped bearer's native ops with the core off (S1.14): the managed-dispatch lifecycle for a
//! `pwg_` work grant, `dispatch.enforcement.denied` for a `pet_` enforcement identity and
//! `run.choose` for a `prg_` run grant (S6.W3).
//!
//! Every other scoped request still reaches the core (S1.15 owns the rest of the scoped door).
//! The grant gate runs here with the request's real params, so the caller-role table (not only
//! liveness) decides, and the handler runs with the bearer in the env slot its kind uses.
use super::{Listener, native_error, native_json};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::sync::Arc;

const BODY_LIMIT: usize = 256 * 1024;

/// The ops a scoped bearer answers natively.
pub(super) fn handles(name: &str) -> bool {
    crate::native::scoped_native(name) || crate::caller_role::RUN_GRANT_OPS.contains(&name)
}

/// Answers a scoped POST to `/v3/ops/<name>`.
pub(super) async fn handle(
    state: &Arc<Listener>,
    req: Request<Body>,
    ctx: pacer_foundation::Ctx,
    name: &str,
) -> Response {
    let bearer = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    let bytes = match axum::body::to_bytes(req.into_body(), BODY_LIMIT + 1).await {
        Ok(bytes) if bytes.len() <= BODY_LIMIT => bytes,
        _ => return native_error(CoreError::new(Code::TooLarge, "body exceeds 256 KiB")),
    };
    let params: Value = match serde_json::from_slice(&bytes) {
        Ok(params) => params,
        Err(_) => return native_error(CoreError::new(Code::InvalidInput, "body is not JSON")),
    };
    let at = ctx.at_now();
    let verdict = {
        let (at, bearer, name, params) =
            (at.clone(), bearer.clone(), name.to_owned(), params.clone());
        tokio::task::spawn_blocking(move || {
            let ports = crate::caller_role::StoreCaller {
                ctx: &at,
                cwd: std::path::PathBuf::new(),
            };
            crate::caller_role::http_grant_gate(
                &ports,
                &pacer_hooks::NoopGrant,
                &bearer,
                &name,
                &params,
            )
        })
        .await
        .unwrap_or_else(|_| Some(Err(CoreError::new(Code::Internal, "grant check failed"))))
    };
    match verdict {
        None => {
            return native_json(
                StatusCode::UNAUTHORIZED,
                CoreError::new(Code::NotAllowed, "Expired or revoked grant").body(),
            );
        }
        Some(Err(error)) => return native_error(error),
        Some(Ok(())) => {}
    }
    if !crate::native::scoped_native(name) {
        return native_error(CoreError::new(
            Code::Unavailable,
            "Scoped operation is unavailable in this build",
        ));
    }
    let Some(op) = state.registry.get(name) else {
        return native_error(CoreError::new(Code::UnknownOp, "unknown operation"));
    };
    let mut scoped = at;
    let slot = if bearer.starts_with("prg_") {
        "PACER_RUN_GRANT"
    } else if bearer.starts_with("pag_") {
        "PACER_ASSISTANT_GRANT"
    } else if bearer.starts_with("pet_") {
        "PACER_ENFORCEMENT_TOKEN"
    } else {
        "PACER_WORK_GRANT"
    };
    // HTTP has no ambient task identity. Bind attempt credentials to their verified task.
    let ports = crate::caller_role::StoreCaller {
        ctx: &scoped,
        cwd: Default::default(),
    };
    if let Some(identity) = crate::caller_role::Ports::bearer(&ports, &bearer) {
        if !identity.task_id.is_empty() {
            scoped.env.insert("PACER_TASK_ID".into(), identity.task_id);
        }
        if identity.kind != crate::caller_role::BearerKind::Run {
            scoped.env.insert("PACER_ROLE".into(), "executor".into());
        }
    }
    scoped.env.insert(slot.to_owned(), bearer);
    // Only the HTTP front door's own cookie or session check may say how a caller authenticated.
    scoped.env.remove(crate::native::msg_ops::CALLER_AUTH_ENV);
    if crate::native::msg_writes::uses_bridge(name) {
        let mut bridge = pacer_message_turns::NativeBridge {
            ctx: scoped.clone(),
        };
        return match crate::native::msg_writes::call(&scoped, name, params, &mut bridge).await {
            Ok(result) => native_json(StatusCode::OK, serde_json::json!({"result": result})),
            Err(error) => native_error(error),
        };
    }
    // These read handlers predate work-grant caller binding and reject the
    // executor role. The gate above has already verified this exact target;
    // retain its bearer and scoped tree projection while invoking the reader.
    if matches!(name, "dispatch.tree" | "dispatch.events") {
        scoped.env.remove("PACER_ROLE");
    }
    let params_id = params.get("id").and_then(Value::as_str).map(str::to_owned);
    let result = if crate::native::core_off_lifecycle(name) {
        crate::native::core_off_lifecycle_call(&scoped, name, params).await
    } else if name == "task.stop" {
        crate::native::task_stop_native(&scoped, params).await
    } else {
        (op.call)(&scoped, params).await
    };
    match result {
        Ok(mut result) => {
            if name == "dispatch.tree" {
                pacer_lifecycle::work_reads::scope_tree_for_grant(
                    &mut result,
                    params_id.as_deref().unwrap_or_default(),
                );
            }
            native_json(StatusCode::OK, serde_json::json!({"result": result}))
        }
        Err(error) => native_error(error),
    }
}
