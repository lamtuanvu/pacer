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
pub(crate) fn uses_effects(op: &str) -> bool {
    agent_ops::uses_effects(op)
}

/// Work-grant callers, and a task worktree as the process directory, whose executor
/// check needs Core (`isExecutorSession` confirms the Orca provider from the strategy).
pub(crate) fn stays_forwarded(ctx: &Ctx, op: &str) -> bool {
    if !agent_ops::uses_effects(op) {
        return false;
    }
    agent_ops::stays_forwarded(ctx)
        || current_dir().is_some_and(|cwd| own_worktree(ctx, &cwd) || orca_worktree(&cwd))
}

/// The caller refusals and schema, without any Core effect.
#[allow(clippy::result_large_err)]
pub(crate) fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<(), CoreError> {
    if agent_ops::uses_effects(op) {
        agent_ops::admit(ctx, op, params)
    } else {
        Err(CoreError::new(Code::UnknownOp, "unknown operation"))
    }
}

#[allow(clippy::result_large_err)]
pub(crate) async fn call(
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

pub(crate) struct HttpEffects {
    pub(crate) target: Option<(u16, String)>,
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

/// The effects for a compiled-in planner, independently of the TypeScript core's presence.
/// The engine still applies the installed-identity guard before any filesystem operation.
pub(crate) fn native_effects(
    ctx: &Ctx,
    params: &Value,
) -> Option<pacer_agent_connect::ops::NativeEffects> {
    let agent = params.get("agent").and_then(Value::as_str)?;
    // TypeScript selects the canonical bundle before installed providers. If the operator
    // disabled it, leave selection and invocation of an external provider with the plugin
    // owner. A malformed strategy likewise must not silently choose a built-in fallback.
    let config = pacer_plugin_ops::public_config(ctx).ok()?;
    if config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == "pacer-planners"))
    {
        return None;
    }
    // External skill discovery still belongs to the plugin owner. Its enabled manifests,
    // grants and captured text must travel together; do not silently drop those skills by
    // substituting an empty native source list during coexistence.
    if config["installed"].as_object().is_some_and(|plugins| {
        plugins.values().any(|grant| {
            grant["agentSkills"]
                .as_array()
                .is_some_and(|skills| !skills.is_empty())
        })
    }) {
        return None;
    }
    pacer_planners::has_planner(agent).then(|| pacer_agent_connect::ops::NativeEffects {
        ctx: ctx.clone(),
        registry: std::sync::Arc::new(pacer_planners::registry()),
    })
}
