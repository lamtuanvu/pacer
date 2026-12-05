//! Wire strings and helpers for `pacer_plugin_host::PluginState`.

use pacer_plugin_host::PluginState;

pub fn wire(state: PluginState) -> &'static str {
    match state {
        PluginState::Disabled => "disabled",
        PluginState::Refused => "refused",
        PluginState::NeedsGrant => "needs_grant",
        PluginState::Idle => "idle",
        PluginState::Starting => "starting",
        PluginState::Ready => "ready",
        PluginState::Failing => "failing",
    }
}

pub fn enabled(state: PluginState) -> bool {
    matches!(
        state,
        PluginState::Idle | PluginState::Starting | PluginState::Ready
    )
}
