//! The link pump, its publish journal, alerts and notifications (design §2.10, R58-R61).
//!
//! `pacer-store` keeps the outbox primitives (`outbox`, `publish`) because config, update and
//! the op crates publish from layers below this one. This crate adds what only the pump uses:
//! the receipt journal that repairs half-written publishes, the pump itself, alerts, the
//! `Notifier` seam, pause expiry, the live-attempt phase events (FIX14) and the stalled-work
//! detector (FIX13). Everything the pump cannot compute itself (status, attention, entity rows,
//! task titles) arrives through [`PumpInputs`], supplied by the service.
#![allow(clippy::result_large_err)]
pub mod alerts;
pub mod entities;
pub mod inputs;
pub mod journal;
pub mod ledger;
pub mod notifier;
pub mod notifier_os;
pub mod notifier_plugins;
pub mod pause;
pub mod phase;
pub mod pump;
pub mod status_events;
pub mod task_data;

pub use inputs::{EntityRow, PassView, PumpInputs, StrategyFile};
pub use notifier::{Notifier, NullNotifier, RecordingNotifier};
pub use notifier_os::OsNotifier;
pub use notifier_plugins::PluginNotifier;
pub use pump::{Pump, PumpError, TickOpts};

/// Clips like `clip` in `envelope.ts`: UTF-16 length, `...` suffix.
pub fn clip(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    format!("{}...", slice_utf16(text, max.saturating_sub(3)))
}

/// `String.prototype.slice(0, max)` over UTF-16 units, dropping a split surrogate pair.
pub fn slice_utf16(text: &str, max: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

/// Display name for a runner id (`executorName` in the view model).
pub fn executor_name(id: Option<&str>) -> &'static str {
    match id.unwrap_or("") {
        "claude-code" => "Claude",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "grok" => "Grok Build",
        "agy" => "Antigravity",
        "byteplus" => "BytePlus",
        "opencode" => "OpenCode",
        "local" => "Local model",
        _ => "the executor",
    }
}

/// `shortGoal`: whitespace collapsed, cut at a word near 90 characters.
pub fn short_goal(goal: &str) -> String {
    let text = goal.split_whitespace().collect::<Vec<_>>().join(" ");
    let max = 90;
    if text.encode_utf16().count() <= max {
        return text;
    }
    let prefix = slice_utf16(&text, max - 1);
    let space = prefix
        .rfind(' ')
        .map(|i| prefix[..i].encode_utf16().count());
    let cut = match space {
        Some(i) if i as f64 > max as f64 / 2.0 => slice_utf16(&prefix, i),
        _ => prefix,
    };
    format!("{cut}…")
}
