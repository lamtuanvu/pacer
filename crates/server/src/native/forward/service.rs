use pacer_foundation::Ctx;
use serde_json::Value;

/// `service.*`, `update.*`, `agent.*` and `limits.refresh` inputs only TypeScript answers.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "agent.detect" => pacer_install::agent_detect_stays_forwarded(ctx, params),
        "agent.preview" | "agent.connect" | "agent.undo" | "agent.disconnect" => {
            crate::native::agent_apply_sync::stays_forwarded(ctx, op)
        }
        "limits.refresh" => {
            pacer_config_ops::limits_refresh_ops::limits_refresh_stays_forwarded(ctx, params)
        }
        "service.install" | "update.apply" => {
            crate::native::install_apply_sync::stays_forwarded(ctx, op)
        }
        "service.handover" | "service.work" => crate::native::handover_sync::stays_forwarded(ctx),
        _ => pacer_update::service_update_stays_forwarded(ctx, op),
    }
}
