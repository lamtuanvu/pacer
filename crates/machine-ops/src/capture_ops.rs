//! Native `desktop.capture.*` (`src/api/ops-desktop.ts`) over the in-memory broker of
//! `pacer-desktop-capture`. The bounded image upload and download routes are in the HTTP layer
//! (`pacer-server`); nothing here runs a screen capture tool or touches the desktop.
#![allow(clippy::result_large_err)]
use crate::client_ops::{client_connected, scoped_caller};
use pacer_desktop_capture::{Window, params, with_broker};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Map, Value};

pub const CAPTURE_OPS: [&str; 6] = [
    "desktop.capture.register",
    "desktop.capture.targets",
    "desktop.capture.request",
    "desktop.capture.claim",
    "desktop.capture.complete",
    "desktop.capture.result",
];

/// The service clock in whole milliseconds, as `Date.now()`.
pub fn now_ms(ctx: &Ctx) -> i64 {
    (ctx.now * 1000.0).floor() as i64
}

/// `client.register capture:true`: the worker credential of a new desktop client.
pub(crate) fn enrol(ctx: &Ctx, client_id: &str) -> Result<String, CoreError> {
    with_broker(&ctx.pacer_home, now_ms(ctx), |b| b.register(client_id))
}

fn text<'a>(p: &'a Map<String, Value>, key: &str) -> &'a str {
    p.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn windows(p: &Map<String, Value>) -> Option<Vec<Window>> {
    let items = p.get("windows")?.as_array()?;
    Some(
        items
            .iter()
            .map(|item| Window {
                label: text(item.as_object().unwrap_or(&Map::new()), "label").to_owned(),
                window_id: text(item.as_object().unwrap_or(&Map::new()), "window_id").to_owned(),
                pid: item.get("pid").and_then(Value::as_f64).unwrap_or(0.0),
            })
            .collect(),
    )
}

fn desktop_connected(ctx: &Ctx, client_id: &str) -> Result<(), CoreError> {
    if client_connected(ctx, client_id, "desktop") {
        Ok(())
    } else {
        Err(CoreError::new(
            Code::NotFound,
            "Desktop instance is not connected",
        ))
    }
}

/// Runs one `desktop.capture.*` operation.
pub fn call(ctx: &Ctx, op: &str, params: &Value) -> Result<Value, CoreError> {
    if scoped_caller(ctx) {
        return Err(CoreError::new(
            Code::NotAllowed,
            format!("{op} is not available to this caller"),
        ));
    }
    let p = params::parse(op, params)?;
    let (home, now) = (ctx.pacer_home.as_path(), now_ms(ctx));
    match op {
        "desktop.capture.register" => {
            desktop_connected(ctx, text(&p, "client_id"))?;
            let token = with_broker(home, now, |b| {
                b.renew(text(&p, "client_id"), text(&p, "worker_token"))
            })?;
            Ok(serde_json::json!({"worker_token": token}))
        }
        "desktop.capture.targets" => with_broker(home, now, |b| Ok(b.targets())),
        "desktop.capture.request" => {
            desktop_connected(ctx, text(&p, "client_id"))?;
            with_broker(home, now, |b| {
                b.request(
                    text(&p, "client_id"),
                    text(&p, "window"),
                    text(&p, "mode"),
                    p.get("window_id").and_then(Value::as_str),
                )
            })
        }
        "desktop.capture.claim" => with_broker(home, now, |b| {
            b.claim(text(&p, "client_id"), text(&p, "worker_token"), windows(&p))
        }),
        "desktop.capture.complete" => with_broker(home, now, |b| {
            b.fail(
                text(&p, "request_id"),
                text(&p, "worker_token"),
                text(&p, "error"),
            )
        }),
        "desktop.capture.result" => with_broker(home, now, |b| b.result(text(&p, "request_id"))),
        _ => Err(CoreError::new(
            Code::UnknownOp,
            format!("unknown operation \"{op}\""),
        )),
    }
}

macro_rules! capture_op {
    ($name:ident, $op:literal) => {
        pub fn $name(ctx: &Ctx, params: Value) -> OpFuture<'_> {
            Box::pin(async move { call(ctx, $op, &params) })
        }
    };
}
capture_op!(capture_register, "desktop.capture.register");
capture_op!(capture_targets, "desktop.capture.targets");
capture_op!(capture_request, "desktop.capture.request");
capture_op!(capture_claim, "desktop.capture.claim");
capture_op!(capture_complete, "desktop.capture.complete");
capture_op!(capture_result, "desktop.capture.result");

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::client_ops;
    use serde_json::json;

    fn ctx(now: f64) -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let ctx = Ctx::with(home.clone(), home.join(".pacer"), Default::default(), now);
        (dir, ctx)
    }

    fn register(ctx: &Ctx, kind: &str) -> Value {
        client_ops::call(
            ctx,
            "client.register",
            json!({"kind": kind, "version": "t", "capture": kind == "desktop"}),
        )
        .unwrap()
    }

    #[test]
    fn only_a_desktop_client_gets_a_worker_and_the_ops_need_a_connected_one() {
        let (_dir, ctx) = ctx(100.0);
        let app = client_ops::call(
            &ctx,
            "client.register",
            json!({"kind": "app", "version": "t"}),
        )
        .unwrap();
        assert!(app.get("capture_worker").is_none());
        let refused = client_ops::call(
            &ctx,
            "client.register",
            json!({"kind": "app", "version": "t", "capture": true}),
        )
        .unwrap_err();
        assert_eq!(refused.code, Code::InvalidInput);
        let desktop = register(&ctx, "desktop");
        let token = desktop["capture_worker"].as_str().unwrap();
        assert_eq!(token.len(), 64);
        let id = desktop["client_id"].as_str().unwrap();
        // The worker's first claim finds nothing.
        let claim = call(
            &ctx,
            "desktop.capture.claim",
            &json!({"client_id": id, "worker_token": token}),
        )
        .unwrap();
        assert_eq!(claim, Value::Null);
        let missing = call(
            &ctx,
            "desktop.capture.request",
            &json!({"client_id": app["client_id"], "window": "main"}),
        )
        .unwrap_err();
        assert_eq!(
            (missing.code, missing.message.as_str()),
            (Code::NotFound, "Desktop instance is not connected")
        );
        let request = call(
            &ctx,
            "desktop.capture.request",
            &json!({"client_id": id, "window": "main"}),
        )
        .unwrap();
        assert_eq!(
            (request["mode"].clone(), request["status"].clone()),
            (json!("window"), json!("pending"))
        );
    }

    #[test]
    fn bad_params_use_zod_text_and_a_scoped_caller_is_refused() {
        let (_dir, mut ctx) = ctx(1.0);
        let error = call(&ctx, "desktop.capture.result", &json!({})).unwrap_err();
        assert_eq!(
            error.message,
            "request_id: Invalid input: expected string, received undefined"
        );
        ctx.env.insert("PACER_WORK_GRANT".into(), "pwg_x".into());
        let error = call(&ctx, "desktop.capture.targets", &json!({})).unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
    }
}
