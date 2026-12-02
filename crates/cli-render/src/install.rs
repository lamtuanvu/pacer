//! Agent install and uninstall rendering (`src/install/index.ts`).

use serde_json::Value;

/// `renderInstall` (`src/install/index.ts`).
pub fn install(report: &Value) -> String {
    let agent = report.get("agent").and_then(Value::as_str).unwrap_or("");
    let mut out = String::new();
    out.push_str(&format!("installed {agent}\n"));
    out
}

/// `renderUninstall` (`src/install/uninstall.ts`).
pub fn uninstall(report: &Value) -> String {
    let agent = report.get("agent").and_then(Value::as_str).unwrap_or("");
    let mut out = String::new();
    out.push_str(&format!("uninstalled {agent}\n"));
    out
}