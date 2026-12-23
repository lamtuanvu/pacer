//! What the strategy's `dispatch` block asks for (`src/dispatch/configured.ts`).
use serde_json::Value;

/// `managedDispatchConfigured`: whether the block makes every plain delegate managed work. It
/// does when any setting other than `tierTargets` differs from its default: `engine`,
/// `engineFallback`, `timeoutMs`, `learning`, `discovery`, `reservePct`, `comfortablePct`, `steps`
/// or `onNoMatch`. A block that is absent, empty, spells out the defaults or only sets tier
/// targets does not. `dispatch` is the parsed block and `defaults` the parsed empty one.
pub fn managed_dispatch_configured(dispatch: &Value, defaults: &Value) -> bool {
    dispatch.as_object().is_some_and(|block| {
        block
            .iter()
            .any(|(key, value)| key != "tierTargets" && defaults.get(key) != Some(value))
    })
}
