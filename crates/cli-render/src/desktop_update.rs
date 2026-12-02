//! Desktop update presentation (`src/view-model/updates.ts`).
//!
//! Only `label` and the adoption confirmation are printed by the CLI. The
//! TUI's `crates/tui/src/updates.rs` is a partial, TUI-specific mirror and is
//! not a drop-in replacement for the full TS view model, so this module ports
//! the shared functions directly (CRATE-4 forbids cli-render → tui).

use serde_json::Value;

pub struct UpdateView {
    pub label: String,
    pub tone: String,
    pub glyph: String,
    pub detail: String,
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn number(value: Option<&Value>) -> f64 {
    value
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

fn has(actions: Option<&Value>, name: &str) -> bool {
    actions
        .and_then(Value::as_array)
        .is_some_and(|rows| rows.iter().any(|a| a.as_str() == Some(name)))
}

fn interrupted_codes(code: &str) -> bool {
    matches!(code, "check_unavailable" | "check_interrupted")
}

fn internal_adapter(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.starts_with("verified desktop update adapter ")
        || lower.starts_with("desktop update adapter ")
        || lower.starts_with("desktop update helper launch was refused")
        || lower.starts_with("desktop update helper failed integrity verification")
        || lower.starts_with("native parent helper launch was refused")
        || lower.starts_with("native parent helper channel is retired")
        || lower.starts_with("desktop update could not be verified")
}

fn retired_channel(status: &Value) -> bool {
    status["error"]["message"].as_str().is_some_and(|message| {
        message
            .to_ascii_lowercase()
            .starts_with("native parent helper channel is retired")
    })
}

/// Port of `desktopUpdateView` (only the fields the CLI prints are used).
pub fn view(status: &Value) -> UpdateView {
    let phase = text(status.get("phase"));
    let target = status
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let checked_null = status.get("checkedAt").is_some_and(Value::is_null);
    let error_message = text(status.get("error").and_then(|e| e.get("message")));
    let error_code = text(status.get("error").and_then(|e| e.get("code")));

    let (mut label, mut tone, mut glyph, mut detail): (String, String, String, String) = match phase.as_str() {
        "idle" => {
            if !target.is_empty() {
                ("Update available".into(), "info".into(), "↓".into(), "An update is available to download.".into())
            } else if checked_null {
                ("Not checked yet".into(), "neutral".into(), "…".into(), "Check for a newer version of pacer.".into())
            } else {
                ("Up to date".into(), "neutral".into(), "✓".into(), "Check for a newer version of pacer.".into())
            }
        }
        "checking" => ("Checking for updates".into(), "info".into(), "…".into(), "Looking for a new version.".into()),
        "downloading" => {
            let total = number(status.get("totalBytes"));
            let detail = if total > 0.0 {
                let percent = (number(status.get("downloadedBytes")) / total * 100.0).floor().clamp(0.0, 100.0);
                format!("{}% downloaded. You can keep working.", format_number(percent))
            } else {
                "Downloading the update. You can keep working.".into()
            };
            ("Downloading update".into(), "info".into(), "↓".into(), detail)
        }
        "ready" => ("Update ready".into(), "info".into(), "↑".into(), "The update is downloaded. Restart when you're ready.".into()),
        "waiting" => {
            let blockers = status.get("blockers").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
            let detail = if blockers > 0 {
                format!(
                    "Update will install when {blockers} running task{} finish{}. You can cancel while it waits.",
                    if blockers == 1 { "" } else { "s" },
                    if blockers == 1 { "es" } else { "" }
                )
            } else {
                "The update will start after active work and sessions finish. You can cancel while it waits.".into()
            };
            ("Waiting for work to finish".into(), "warn".into(), "…".into(), detail)
        }
        "reserved" => ("Preparing update".into(), "info".into(), "…".into(), "Installation has started. Cancellation is no longer available.".into()),
        "installing" => ("Installing update".into(), "info".into(), "…".into(), "pacer will restart when installation finishes. Cancellation is no longer available.".into()),
        "verifying" => ("Starting the updated app".into(), "info".into(), "…".into(), "Checking that the updated app and service are ready.".into()),
        "complete" => ("Updated".into(), "good".into(), "✓".into(), "The updated app is ready.".into()),
        "rolling-back" => ("Restoring the previous version".into(), "warn".into(), "…".into(), "The update couldn't start. Restoring your previous version.".into()),
        "restored" => ("Previous version restored".into(), "warn".into(), "!".into(), "The update couldn't start. Your previous version has been restored.".into()),
        "error" => {
            let detail = if !error_message.is_empty() && !internal_adapter(&error_message) {
                error_message.clone()
            } else {
                "The update couldn't finish. Check again when you're ready.".into()
            };
            ("Update needs attention".into(), "bad".into(), "!".into(), detail)
        }
        "recovery-failed" => (
            "Recovery needs attention".into(), "bad".into(), "!".into(),
            "An update didn't finish, and pacer couldn't put the previous version back on its own. Your tasks and settings are safe. Keep this app installed and leave the files in your pacer folder as they are: pacer needs them to recover. Quit pacer, then report the problem at github.com/lamtuanvu/pacer/issues.".into()
        ),
        _ => ("Update status unavailable".into(), "neutral".into(), "?".into(), "Refresh the status or use a compatible desktop app.".into()),
    };

    let adoption = status.get("adoption").filter(|value| !value.is_null());
    let adoption_phase = adoption.map(|a| text(a.get("phase"))).unwrap_or_default();
    let interrupted = phase == "error"
        && target.is_empty()
        && !matches!(
            adoption_phase.as_str(),
            "waiting" | "reserved" | "installing" | "verifying" | "recovery-failed"
        )
        && (interrupted_codes(&error_code)
            || (error_code == "update_failed"
                && matches!(
                    error_message.as_str(),
                    "Verified desktop update adapter is unavailable"
                        | "Desktop update adapter closed before successful completion"
                        | "Desktop update adapter operation was cancelled"
                        | "Desktop update adapter operation timed out"
                )));
    if interrupted {
        label = "Couldn't check for updates".into();
        tone = "neutral".into();
        glyph = "?".into();
        detail = "pacer couldn't check for updates. Check your connection, then choose Check for updates to try again.".into();
    } else if phase == "error" && !target.is_empty() && interrupted_codes(&error_code) {
        label = "Update available".into();
        tone = "info".into();
        glyph = "↓".into();
        detail = "An update is available to download. The latest check couldn't complete.".into();
    } else if phase == "error" && retired_channel(status) {
        detail = "Updates stopped working until pacer's service restarts. Restart pacer, then check again.".into();
    }

    let actions = status.get("actions");
    if status.get("ownership").and_then(Value::as_str) == Some("attached")
        && phase == "idle"
        && actions.and_then(Value::as_array).is_some_and(Vec::is_empty)
    {
        detail = "This desktop is connected to an externally managed service. Update that service separately.".into();
    }
    if status.get("ownership").and_then(Value::as_str) == Some("attached")
        && adoption.is_some()
        && matches!(adoption_phase.as_str(), "available" | "cancelled")
        && has(actions, "adopt")
    {
        label = "Externally managed service".into();
        tone = "neutral".into();
        glyph = "…".into();
        detail = "Use the bundled service to let the desktop manage this installation and enable desktop updates.".into();
    }
    if adoption.is_some()
        && !matches!(adoption_phase.as_str(), "available" | "cancelled")
        && (!matches!(adoption_phase.as_str(), "committed" | "restored")
            || ((phase == "idle" || phase == "complete") && target.is_empty()))
    {
        let (l, t, g, d) = match adoption_phase.as_str() {
            "waiting" => (
                "Waiting to switch services",
                "warn",
                "…",
                "The service will change after active work and sessions finish. You can cancel while it waits.",
            ),
            "reserved" => (
                "Preparing service change",
                "info",
                "…",
                "The service change has started. Cancellation is no longer available.",
            ),
            "installing" => (
                "Switching services",
                "info",
                "…",
                "pacer is switching to the bundled desktop service.",
            ),
            "verifying" => (
                "Checking the desktop service",
                "info",
                "…",
                "Checking the new service and reconnecting this desktop.",
            ),
            "committed" => (
                "Desktop service is ready",
                "good",
                "✓",
                "The desktop now manages this service. Your tasks and settings are preserved.",
            ),
            "restored" => (
                "Previous service restored",
                "warn",
                "!",
                "The service change could not finish. The original service has been restored.",
            ),
            "recovery-failed" => (
                "Service recovery needs attention",
                "bad",
                "!",
                "The original service could not be restored automatically. Keep your data and recovery files in place and report the problem at github.com/lamtuanvu/pacer/issues.",
            ),
            _ => (
                "Service status unavailable",
                "neutral",
                "?",
                "Refresh the service status.",
            ),
        };
        label = l.into();
        tone = t.into();
        glyph = g.into();
        detail = d.into();
    }
    if error_code == "coordination_failed" {
        label = "Rechecking update".into();
        tone = "warn".into();
        glyph = "…".into();
        detail = error_message.clone();
    } else if error_code == "notification_failed" {
        label = "Update status delayed".into();
        tone = "warn".into();
        glyph = "…".into();
        detail = error_message.clone();
    }
    UpdateView {
        label,
        tone,
        glyph,
        detail,
    }
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

/// Port of `desktopAdoptionConfirmation` (`src/view-model/updates.ts:147-151`).
pub fn adoption_confirmation(status: &Value) -> Result<String, String> {
    let adoption = status.get("adoption").filter(|value| !value.is_null());
    let phase = adoption.map(|a| text(a.get("phase"))).unwrap_or_default();
    if adoption.is_none()
        || !has(status.get("actions"), "adopt")
        || !matches!(phase.as_str(), "available" | "cancelled" | "restored")
    {
        return Err("Service adoption is no longer available. Refresh its status.".into());
    }
    let adoption = adoption.unwrap_or(&Value::Null);
    Ok(format!(
        "Replace {} with {} for service {} on port {}? The desktop will manage this service. Active work finishes first; tasks, accounts and settings are preserved.",
        text(adoption.get("currentServiceExecutable")),
        text(adoption.get("replacementServiceExecutable")),
        text(adoption.get("serviceLabel")),
        text(adoption.get("port"))
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ready_label_and_adoption_confirmation() {
        let status = json!({
            "phase": "ready", "current": "1.0.0", "target": "1.1.0",
            "installationId": "desktop", "revision": 7, "actions": ["adopt"],
            "adoption": {
                "phase": "available", "revision": 0,
                "currentServiceExecutable": "/opt/pacer/bin/pacer",
                "replacementServiceExecutable": "/Applications/pacer.app/Contents/Resources/pacer",
                "serviceLabel": "com.pacer.serve", "port": 7433
            }
        });
        assert_eq!(view(&status).label, "Update ready");
        assert_eq!(
            adoption_confirmation(&status).unwrap_or_default(),
            "Replace /opt/pacer/bin/pacer with /Applications/pacer.app/Contents/Resources/pacer for service com.pacer.serve on port 7433? The desktop will manage this service. Active work finishes first; tasks, accounts and settings are preserved."
        );
    }
}
