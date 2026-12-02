//! Doctor check rendering (`src/install/doctor.ts:253-263`, `doctor-remedy.ts:70-84`).

use serde_json::Value;

fn field(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// `remedyCommand` (`src/install/doctor-remedy.ts:70-84`).
fn remedy_command(remedy: Option<&Value>) -> Option<String> {
    let remedy = remedy?;
    let op = field(remedy, "op");
    let param = |key: &str| -> Option<String> {
        remedy
            .get("params")
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    match op.as_str() {
        "limits.refresh" => Some(format!(
            "pacer limits refresh{}",
            param("account").map(|a| format!(" {}", quote(&a))).unwrap_or_default()
        )),
        "service.install" => Some(if remedy.get("kind").and_then(Value::as_str) == Some("internal") {
            "pacer service restart".to_string()
        } else {
            "pacer service install".to_string()
        }),
        "agent.preview" | "agent.connect" => {
            param("agent").map(|a| format!("pacer install {}", quote(&a)))
        }
        "runner.block" => param("id").map(|id| format!("pacer executor block {}", quote(&id))),
        "account.signin" | "doctor.fix.delegate" | "notifications.request" | "notifications.test" => {
            Some(format!(
                "pacer api call {} --params {}",
                op,
                quote(&serde_json::to_string(remedy.get("params").unwrap_or(&Value::Null)).unwrap_or_default())
            ))
        }
        _ => remedy
            .get("url")
            .and_then(Value::as_str)
            .map(|url| format!("open {}", quote(url))),
    }
}

/// `renderDoctor` (`src/install/doctor.ts:253-263`).
pub fn render(checks: &Value) -> String {
    let Some(checks) = checks.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for check in checks {
        let level = field(check, "level");
        let badge = if level == "fail" { "FAIL" } else { &level };
        let name = field(check, "name");
        let detail = field(check, "detail");
        let fix = field(check, "fix");
        let command = check.get("remedy").and_then(|r| remedy_command(Some(r)));
        out.push_str(&format!("[{badge}] {name}: {detail}\n"));
        if !fix.is_empty() {
            out.push_str(&format!("  fix: {fix}\n"));
        }
        if let Some(command) = command {
            if command != fix {
                out.push_str(&format!("  run: {command}\n"));
            }
        }
    }
    out
}