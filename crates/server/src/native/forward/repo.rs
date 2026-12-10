use pacer_foundation::Ctx;
use serde_json::Value;

/// `issue.*` inputs only the TypeScript repository reader handles (S6 owns them). The
/// repository registry and messaging policy operations are always native.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    repo_registry_stays_forwarded(ctx, op, params)
}

/// `issue.*` inputs that only the TypeScript repository reader handles.
pub fn repo_registry_stays_forwarded(ctx: &Ctx, op: &str, _params: &Value) -> bool {
    pacer_issues::issue_stays_forwarded(ctx, op)
}
