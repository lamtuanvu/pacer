//! Per-area native operation registration.
//!
//! Each area owns one small module in `crates/server/src/native/register/`,
//! exposing `ops() -> &'static [NativeOp]` for its operations. [`native_ops`]
//! builds one flat list from those per-area functions, so a lane edits only its
//! own area's file and the op set stays a single list.

pub(crate) mod account;
pub(crate) mod assistant;
pub(crate) mod canvas;
pub(crate) mod client;
pub(crate) mod config;
pub(crate) mod desktop;
pub(crate) mod discovery;
pub(crate) mod dispatch;
pub(crate) mod engine;
pub(crate) mod files;
pub(crate) mod host;
pub(crate) mod insights;
pub(crate) mod job;
pub(crate) mod machine;
pub(crate) mod messaging;
pub(crate) mod meta;
pub(crate) mod repo;
pub(crate) mod runner;
pub(crate) mod service;
pub(crate) mod session;
pub(crate) mod setup;
pub(crate) mod status;
pub(crate) mod strategy;
pub(crate) mod task;
pub(crate) mod task_admit;
pub(crate) mod terminal;
pub(crate) mod workflow;

use pacer_foundation::api::NativeOp;

/// Clone `src` into `dst`, field by field (`NativeOp` is not `Clone`).
fn push_all(dst: &mut Vec<NativeOp>, src: &'static [NativeOp]) {
    dst.extend(src.iter().map(|op| NativeOp {
        name: op.name,
        call: op.call,
    }));
}

/// One flat list built from the per-area registration modules, plus the
/// test-only operations under the `test-ops` feature.
pub(crate) fn native_ops() -> &'static [NativeOp] {
    static ALL: std::sync::OnceLock<Vec<NativeOp>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut ops: Vec<NativeOp> = Vec::new();
        push_all(&mut ops, account::ops());
        push_all(&mut ops, assistant::ops());
        push_all(&mut ops, client::ops());
        push_all(&mut ops, canvas::ops());
        push_all(&mut ops, config::ops());
        push_all(&mut ops, desktop::ops());
        push_all(&mut ops, discovery::ops());
        push_all(&mut ops, dispatch::ops());
        push_all(&mut ops, engine::ops());
        push_all(&mut ops, files::ops());
        push_all(&mut ops, host::ops());
        push_all(&mut ops, insights::ops());
        push_all(&mut ops, job::ops());
        push_all(&mut ops, machine::ops());
        push_all(&mut ops, messaging::ops());
        push_all(&mut ops, meta::ops());
        push_all(&mut ops, repo::ops());
        push_all(&mut ops, runner::ops());
        push_all(&mut ops, service::ops());
        push_all(&mut ops, session::ops());
        push_all(&mut ops, setup::ops());
        push_all(&mut ops, status::ops());
        push_all(&mut ops, strategy::ops());
        push_all(&mut ops, task::ops());
        push_all(&mut ops, task_admit::ops());
        push_all(&mut ops, terminal::ops());
        push_all(&mut ops, workflow::ops());
        #[cfg(feature = "test-ops")]
        push_all(&mut ops, test_ops());
        ops
    })
}

#[cfg(feature = "test-ops")]
fn test_ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "test.echo",
            call: echo,
        },
        NativeOp {
            name: "_debug.native",
            call: debug,
        },
    ]
}

#[cfg(feature = "test-ops")]
fn echo(
    _: &pacer_foundation::Ctx,
    params: serde_json::Value,
) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move {
        if std::env::var("PACER_TEST_ECHO_BREAK").as_deref() == Ok("1") {
            Ok(serde_json::json!({"broken": true}))
        } else {
            Ok(params)
        }
    })
}

#[cfg(feature = "test-ops")]
fn debug(_: &pacer_foundation::Ctx, _: serde_json::Value) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move {
        let forward = std::env::var("PACER_FORWARD_OPS").unwrap_or_default();
        Ok(serde_json::json!(crate::native::registry(&forward).names()))
    })
}
