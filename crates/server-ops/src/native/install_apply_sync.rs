//! Service-install compatibility effects. Binary update is registered directly as a native op.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_install::install_ops::{self, ServiceEffects};
use pacer_messaging_ops::msg_ops::{current_dir, orca_worktree, own_worktree};
use pacer_update::apply;
use serde_json::{Value, json};

/// Ops a front door dispatches natively through [`admit`], then Core.
pub fn uses_effects(op: &str) -> bool {
    install_ops::uses_effects(op)
}

/// Work-grant callers, and a task worktree as the process directory, whose executor
/// check needs Core (`isExecutorSession` confirms the Orca provider from the strategy). With the
/// core off nothing forwards: the caller table refuses a grant or a task worktree (both are
/// upgrade operations) before the request reaches here (SW4-1).
pub fn stays_forwarded(ctx: &Ctx, op: &str) -> bool {
    if pacer_foundation::core_off::is_off() {
        return false;
    }
    let grant = match op {
        "service.install" => install_ops::stays_forwarded(ctx),
        "update.apply" => apply::stays_forwarded(ctx),
        _ => return false,
    };
    grant || current_dir().is_some_and(|cwd| own_worktree(ctx, &cwd) || orca_worktree(&cwd))
}

/// Core-off, the ops that run natively without any Core effect.
pub async fn call_core_off(ctx: &Ctx, op: &str, params: Value) -> Option<Result<Value, CoreError>> {
    match op {
        "service.install" if pacer_foundation::core_off::is_off() => {
            Some(install_ops::service_install_native(ctx, params).await)
        }
        _ => None,
    }
}

/// The caller refusals and schema, without any Core effect.
#[allow(clippy::result_large_err)]
pub fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<(), CoreError> {
    match op {
        "service.install" => install_ops::admit(ctx, params),
        "update.apply" => apply::admit(ctx, params),
        _ => Err(CoreError::new(Code::UnknownOp, "unknown operation")),
    }
}

#[allow(clippy::result_large_err)]
pub async fn call<E: ServiceEffects>(
    ctx: &Ctx,
    op: &str,
    params: Value,
    effects: &mut E,
) -> Result<Value, CoreError> {
    match op {
        "service.install" if pacer_foundation::core_off::is_off() => {
            install_ops::service_install_native(ctx, params).await
        }
        "service.install" => install_ops::service_install(ctx, params, effects).await,
        "update.apply" => apply::update_apply(ctx, params).await,
        _ => Err(CoreError::new(Code::UnknownOp, "unknown operation")),
    }
}

pub struct HttpEffects {
    pub target: Option<(u16, String)>,
}

impl HttpEffects {
    fn effect(&mut self, bridge: &'static str, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            crate::native::core_bridge_sync::http(
                self.target.clone(),
                bridge,
                json!({ "request": request }),
            )
            .await
        })
    }
}

impl ServiceEffects for HttpEffects {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        self.effect("service.effects", request)
    }
}
