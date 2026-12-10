//! The eight operations retired from the client protocol (decision B18, A2): `desktop.reconcile.*`
//! and `apps.*`. Each answers `not_allowed` with a fixed message, so an older client gets a
//! clear refusal instead of "unknown operation". Their protocol entries stay for one release.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, NativeOp, OpFuture},
};
use serde_json::Value;

/// The retired operation names.
pub const RETIRED: [&str; 8] = [
    "desktop.reconcile.status",
    "desktop.reconcile.request",
    "desktop.reconcile.cancel",
    "apps.list",
    "apps.add",
    "apps.update",
    "apps.open",
    "apps.remove",
];

/// The refusal for `op`: `not_allowed`, "retired in this version: <op>".
pub fn refusal(op: &str) -> CoreError {
    CoreError::new(Code::NotAllowed, format!("retired in this version: {op}"))
}

macro_rules! retired_op {
    ($name:literal) => {
        NativeOp {
            name: $name,
            call: {
                fn call<'a>(_: &'a Ctx, _: Value) -> OpFuture<'a> {
                    Box::pin(async { Err(refusal($name)) })
                }
                call
            },
        }
    };
}

/// Registry entries for the eight refusals.
pub fn ops() -> &'static [NativeOp] {
    &[
        retired_op!("desktop.reconcile.status"),
        retired_op!("desktop.reconcile.request"),
        retired_op!("desktop.reconcile.cancel"),
        retired_op!("apps.list"),
        retired_op!("apps.add"),
        retired_op!("apps.update"),
        retired_op!("apps.open"),
        retired_op!("apps.remove"),
    ]
}

#[cfg(test)]
mod tests;
