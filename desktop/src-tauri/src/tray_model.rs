use crate::app_update::{Phase, State};
use serde_json::Value;

/// Only native tray state; the popover page owns the detailed service view.
#[derive(Clone, Debug)]
pub struct TrayModel {
    pub title: String,
    pub paused: bool,
    /// Text description of the menu-bar item, so the label is available, not only a glyph.
    pub tooltip: String,
    /// A failure that needs the user. The tray icon shows the red attention dot.
    pub alert: bool,
    /// Whether an update or adoption transaction is in flight; None unless built from a snapshot.
    pub transaction: Option<bool>,
    /// A service adoption that needs attention, from the service's status.
    pub adoption: Option<UpdateIndicator>,
}

/// The menu-bar form of an update or service-adoption fact, in the shared views' words (UI-10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateIndicator {
    pub glyph: &'static str,
    pub tone: &'static str,
    pub label: &'static str,
}

/// A service adoption that needs attention: a failed recovery first, then any in progress.
/// Adoption is the service's own flow; its update fields are ignored (ADR 0034).
pub fn adoption_indicator(updates: &[Value]) -> Option<UpdateIndicator> {
    let phases = || updates.iter().filter_map(|update| update["adoption"]["phase"].as_str());
    let phase = phases().find(|phase| *phase == "recovery-failed").or_else(|| {
        phases().find(|phase| !matches!(*phase, "available" | "cancelled" | "committed"))
    })?;
    // The same words as `desktopUpdateView` in src/view-model/updates.ts.
    let (glyph, tone, label) = match phase {
        "waiting" => ("…", "warn", "Waiting to switch services"),
        "reserved" => ("…", "info", "Preparing service change"),
        "installing" => ("…", "info", "Switching services"),
        "verifying" => ("…", "info", "Checking the desktop service"),
        "restored" => ("!", "warn", "Previous service restored"),
        "recovery-failed" => ("!", "bad", "Service recovery needs attention"),
        _ => ("?", "neutral", "Service status unavailable"),
    };
    Some(UpdateIndicator { glyph, tone, label })
}

/// The app's own updater (ADR 0034): shown when `appUpdateAttention` in
/// src/view-model/app-update.ts is set, in the words of its `appUpdateView`.
pub fn app_update_indicator(state: &State) -> Option<UpdateIndicator> {
    let (glyph, tone, label) = match state.phase {
        Phase::Available => ("↓", "info", "Update available"),
        Phase::Failed if state.version.is_some() => ("!", "bad", "Update didn't finish"),
        _ => return None,
    };
    Some(UpdateIndicator { glyph, tone, label })
}

impl TrayModel {
    /// Adds one indicator's glyph, its description and, for a failure, the attention dot:
    /// the service adoption's, unless only the app's `update` is a failure.
    pub fn with_update(mut self, update: Option<UpdateIndicator>) -> Self {
        let failed = |indicator: UpdateIndicator| indicator.tone == "bad";
        let shown = match self.adoption {
            Some(adoption) if failed(adoption) || !update.is_some_and(failed) => Some(adoption),
            _ => update,
        };
        if let Some(update) = shown {
            self.title = format!("{} {}", self.title, update.glyph);
            self.tooltip = format!("pacer: {}", update.label);
            self.alert = update.tone == "bad";
        }
        self
    }

    /// Everything the menu-bar item takes from a snapshot. The service's `desktopUpdates`
    /// only says whether a transaction is in flight and how a service adoption is going.
    pub fn without_update(raw: &Value) -> Self {
        let s = raw.get("snapshot").unwrap_or(raw);
        let planner = &s["planner"];
        let name = planner["label"]
            .as_str()
            .or_else(|| planner["name"].as_str())
            .or_else(|| s["budget"]["planner"].as_str())
            .unwrap_or("Planner");
        let provider = s["budget"]["providers"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["id"].as_str() == Some(name)));
        let pct = planner["usedPct"]
            .as_f64()
            .or_else(|| provider.and_then(|p| p["usedPct"].as_f64()))
            .filter(|p| p.is_finite());
        let percent = pct
            .map(|p| format!("{:.0}%", p.clamp(0., 100.)))
            .unwrap_or_else(|| "—".into());
        // Only service-owned counts determine the attention dot. Do not infer a verdict from task states.
        let count = s["counts"]["attention"]
            .as_u64()
            .or_else(|| s["counts"]["needsYou"].as_u64())
            .unwrap_or(0);
        Self {
            title: format!("{percent}{}", if count > 0 { " •" } else { "" }),
            paused: s["pause"].is_object(),
            tooltip: "pacer".into(),
            alert: false,
            adoption: s["desktopUpdates"]
                .as_array()
                .and_then(|updates| adoption_indicator(updates)),
            transaction: Some(
                s["desktopUpdates"]
                    .as_array()
                    .is_some_and(|updates| transaction_in_flight(updates)),
            ),
        }
    }
}

/// Whether any update or adoption is waiting, reserved, installing, verifying, rolling back,
/// restoring or recovering. The snapshot only
/// lists installations of the service this desktop is connected to.
pub fn transaction_in_flight(updates: &[Value]) -> bool {
    let active = |phase: &Value| matches!(phase.as_str(), Some("waiting" | "reserved" | "installing" | "verifying" | "rolling-back" | "restoring" | "recovering"));
    updates
        .iter()
        .any(|update| active(&update["phase"]) || active(&update["adoption"]["phase"]))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn the_title_shows_usage_attention_and_pause() {
        let model = TrayModel::without_update(
            &json!({"planner":{"usedPct":42},"counts":{"attention":2},"pause":{}}),
        );
        assert_eq!((model.title.as_str(), model.tooltip.as_str()), ("42% •", "pacer"));
        assert!(model.paused);
        assert!(!model.alert);
        assert_eq!(model.with_update(None).title, "42% •");
    }
    #[test]
    fn the_apps_own_update_state_drives_the_indicator() {
        // A service from before ADR 0034 may still report an old update.
        let snapshot = json!({"planner":{"usedPct":42},"desktopUpdates":[{"phase":"recovery-failed","target":"1.1.0"}]});
        let updates = crate::app_update::AppUpdate::new("1.0.0", true, None);
        let mut state = updates.state();
        let show = |state: &State| {
            TrayModel::without_update(&snapshot).with_update(app_update_indicator(state))
        };
        for phase in [Phase::Idle, Phase::Checking, Phase::UpToDate, Phase::Downloading, Phase::Installing, Phase::Unsupported, Phase::Failed] {
            state.phase = phase;
            let model = show(&state);
            assert_eq!((model.title.as_str(), model.tooltip.as_str(), model.alert), ("42%", "pacer", false), "{phase:?}");
        }
        state.version = Some("1.1.0".into());
        state.phase = Phase::Available;
        let model = show(&state);
        assert_eq!((model.title.as_str(), model.tooltip.as_str(), model.alert), ("42% ↓", "pacer: Update available", false));
        state.phase = Phase::Failed;
        let model = show(&state);
        assert_eq!((model.title.as_str(), model.tooltip.as_str(), model.alert), ("42% !", "pacer: Update didn't finish", true));
    }
    #[test]
    fn service_adoption_attention_stays_beside_the_apps_update() {
        let snapshot = |phase: &str| json!({"desktopUpdates":[
            {"phase":"recovery-failed","target":"9.9.9","adoption":{"phase":phase}}
        ]});
        let available = Some(UpdateIndicator { glyph: "↓", tone: "info", label: "Update available" });
        let failed = Some(UpdateIndicator { glyph: "!", tone: "bad", label: "Update didn't finish" });
        let show = |phase: &str, update| {
            let model = TrayModel::without_update(&snapshot(phase)).with_update(update);
            (model.tooltip, model.alert)
        };
        for (phase, label) in [
            ("waiting", "Waiting to switch services"),
            ("reserved", "Preparing service change"),
            ("installing", "Switching services"),
            ("verifying", "Checking the desktop service"),
            ("restored", "Previous service restored"),
        ] {
            assert_eq!(show(phase, None), (format!("pacer: {label}"), false), "{phase}");
            assert_eq!(show(phase, available), (format!("pacer: {label}"), false), "{phase}");
            assert_eq!(show(phase, failed), ("pacer: Update didn't finish".into(), true), "{phase}");
        }
        for update in [None, available, failed] {
            assert_eq!(show("recovery-failed", update), ("pacer: Service recovery needs attention".into(), true));
        }
        // A settled adoption says nothing, whatever the service's update fields claim.
        for phase in ["available", "cancelled", "committed"] {
            assert_eq!(show(phase, None), ("pacer".into(), false), "{phase}");
            assert_eq!(show(phase, available), ("pacer: Update available".into(), false), "{phase}");
        }
        let two = json!({"desktopUpdates":[{"adoption":{"phase":"waiting"}},{"adoption":{"phase":"recovery-failed"}}]});
        assert!(TrayModel::without_update(&two).with_update(None).alert);
    }
    #[test]
    fn update_and_adoption_transactions_are_in_flight() {
        let update = |phase: &str| json!({"desktopUpdates":[{"phase":phase,"target":"1.1.0"}]});
        let adopting = |phase: &str| json!({"desktopUpdates":[{"phase":"idle","target":null,"adoption":{"phase":phase}}]});
        for phase in ["waiting", "reserved", "installing", "verifying", "rolling-back", "restoring", "recovering"] {
            assert_eq!(TrayModel::without_update(&update(phase)).transaction, Some(true), "{phase}");
            assert_eq!(TrayModel::without_update(&adopting(phase)).transaction, Some(true), "{phase}");
        }
        for phase in ["idle", "ready", "available", "cancelled", "committed"] {
            assert_eq!(TrayModel::without_update(&update(phase)).transaction, Some(false), "{phase}");
            assert_eq!(TrayModel::without_update(&adopting(phase)).transaction, Some(false), "{phase}");
        }
        assert_eq!(TrayModel::without_update(&Value::Null).transaction, Some(false));
    }
    #[test]
    fn planner_percentage_and_service_owned_attention_dot() {
        let m = TrayModel::without_update(
            &json!({"planner":{"label":"Codex","usedPct":42.4},"counts":{"needsYou":2}}),
        );
        assert_eq!(m.title, "42% •");
        assert!(
            !TrayModel::without_update(&json!({"attention":[{"id":"t-1"}]}))
                .title
                .contains('•')
        );
        assert_eq!(
            TrayModel::without_update(&json!({"planner":{"usedPct":110}})).title,
            "100%"
        );
    }
    #[test]
    fn pause_and_attention_count_precedence() {
        let m = TrayModel::without_update(
            &json!({"pause":{"until":123},"counts":{"attention":0,"needsYou":9}}),
        );
        assert!(m.paused);
        assert!(!m.title.contains('•'));
        assert!(!TrayModel::without_update(&json!({"pause":null})).paused);
    }
    #[test]
    fn v3_snapshot_uses_planner_counts_and_pause() {
        let m = TrayModel::without_update(&json!({
            "protocol": "3.0.0",
            "seq": 1000000000003_u64,
            "snapshot": {
                "planner": {"label": "Codex", "usedPct": 42.4},
                "counts": {"attention": 2},
                "pause": {"until": 123},
                "service": {"starting": false},
                "future": true
            }
        }));
        assert_eq!(m.title, "42% •");
        assert!(m.paused);
    }
    #[test]
    fn legacy_snapshot_and_missing_fields() {
        let m = TrayModel::without_update(
            &json!({"snapshot":{"budget":{"planner":"codex","providers":[{"id":"codex","usedPct":31}]}}}),
        );
        assert_eq!(m.title, "31%");
        assert_eq!(TrayModel::without_update(&Value::Null).title, "—");
    }
}
