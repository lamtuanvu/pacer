//! Front-door dispatch for native `agent.preview`, `agent.connect`, `agent.undo` and
//! `agent.disconnect`.
//!
//! Rust admits callers and runs the compiled-in planners in either core mode. Requests without
//! a native planner retain the private Core effects bridge; work grants and executor worktrees
//! retain their existing forwarded authorization path.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_install::agent_ops::{self, AgentEffects};
use pacer_messaging_ops::msg_ops::{current_dir, orca_worktree, own_worktree};
use serde_json::{Value, json};

/// Ops a front door dispatches natively through [`admit`], then Core.
pub fn uses_effects(op: &str) -> bool {
    agent_ops::uses_effects(op)
}

/// Work-grant callers, and a task worktree as the process directory, whose executor
/// check needs Core (`isExecutorSession` confirms the Orca provider from the strategy). With the
/// core off nothing forwards: the caller table refuses a grant or a task worktree where the
/// operation is closed to executors, and the request is otherwise answered here (SW4-1).
pub fn stays_forwarded(ctx: &Ctx, op: &str) -> bool {
    if !agent_ops::uses_effects(op) || pacer_foundation::core_off::is_off() {
        return false;
    }
    agent_ops::stays_forwarded(ctx)
        || current_dir().is_some_and(|cwd| own_worktree(ctx, &cwd) || orca_worktree(&cwd))
}

/// The caller refusals and schema, without any Core effect.
#[allow(clippy::result_large_err)]
pub fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<(), CoreError> {
    if agent_ops::uses_effects(op) {
        agent_ops::admit(ctx, op, params)
    } else {
        Err(CoreError::new(Code::UnknownOp, "unknown operation"))
    }
}

#[allow(clippy::result_large_err)]
pub async fn call(
    ctx: &Ctx,
    op: &str,
    params: Value,
    effects: &mut dyn AgentEffects,
) -> Result<Value, CoreError> {
    if agent_ops::uses_effects(op) {
        agent_ops::agent_call(ctx, op, params, effects).await
    } else {
        Err(CoreError::new(Code::UnknownOp, "unknown operation"))
    }
}

pub struct HttpEffects {
    pub target: Option<(u16, String)>,
}

impl AgentEffects for HttpEffects {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            crate::native::core_bridge_sync::http(
                self.target.clone(),
                "agent.effects",
                json!({ "request": request }),
            )
            .await
        })
    }
}

/// The effects for a planner this process can serve, independently of the TypeScript core's
/// presence: the canonical bundle, or (with it off) an installed planner plugin the serving host
/// runs. Where neither is available the request keeps the private Core effects bridge (the TS core
/// owns its own plugin host); with the core off there is no bridge, so an agent no planner serves
/// meets an empty registry and the engine's own `plugin_unavailable` refusal, which also covers a
/// strategy or plugin config the loader cannot read (SW4-2). The engine still applies the
/// installed-identity guard before any filesystem operation.
pub fn native_effects(
    ctx: &Ctx,
    params: &Value,
) -> Option<pacer_agent_connect::ops::NativeEffects> {
    let agent = params.get("agent").and_then(Value::as_str)?;
    let core_off = pacer_foundation::core_off::is_off();
    let unserved = || {
        // No planner serves the request and there is no core to ask: the engine refuses it.
        core_off.then(|| pacer_agent_connect::ops::NativeEffects {
            ctx: ctx.clone(),
            registry: std::sync::Arc::new(pacer_agent_connect::ops::Registry::new(Vec::new())),
        })
    };
    // A malformed strategy or plugin config must not silently choose a built-in fallback.
    if !super::plugin_skills::answers_natively(ctx) {
        return unserved();
    }
    let Ok(registry) = super::plugin_skills::registry(ctx) else {
        return unserved();
    };
    if registry.find_for_removal(agent).is_none() {
        return unserved();
    }
    Some(pacer_agent_connect::ops::NativeEffects {
        ctx: ctx.clone(),
        registry: std::sync::Arc::new(registry),
    })
}
