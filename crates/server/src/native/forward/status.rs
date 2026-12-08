use pacer_foundation::Ctx;
use serde_json::Value;

/// `mode.hold`, `routing.route` and `task.retry_options` inputs only TypeScript answers.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "mode.hold" => pacer_config_ops::engine_ops::mode_hold_stays_forwarded(ctx, params),
        "routing.route" => crate::native::status_ops::routing_route_stays_forwarded(ctx, params),
        "task.retry_options" => {
            crate::native::status_ops::task_retry_options_stays_forwarded(ctx)
        }
        _ => false,
    }
}