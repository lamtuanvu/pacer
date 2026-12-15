use pacer_foundation::Ctx;
use serde_json::Value;

/// `service.*`, `update.*`, `agent.*` inputs only TypeScript answers.
pub fn stays_forwarded(ctx: &Ctx, op: &str, _params: &Value) -> bool {
    match op {
        "agent.preview" | "agent.connect" | "agent.undo" | "agent.disconnect" => {
            crate::native::agent_apply_sync::stays_forwarded(ctx, op)
        }
        "service.install" | "update.apply" => {
            crate::native::install_apply_sync::stays_forwarded(ctx, op)
        }
        "service.handover" | "service.work" => pacer_update::handover::stays_forwarded(ctx),
        _ => pacer_update::service_update_stays_forwarded(ctx, op),
    }
}
