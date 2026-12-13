//! The wire shape of a doctor finding (`packages/view-model/src/wire/doctor.ts`) and the
//! remedies a finding may carry (`doctor-remedy.ts`): one remedy per warning or failure.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
    Info,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Evidence {
    Configured,
    Tested,
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Auto,
    Review,
    User,
    Agent,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Remedy {
    pub kind: Kind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remedy: Option<Remedy>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "js_seconds"
    )]
    pub tested_at: Option<f64>,
}

/// A whole number of seconds prints without a fraction, as `JSON.stringify` writes it.
fn js_seconds<S: serde::Serializer>(value: &Option<f64>, out: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) if v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 => {
            out.serialize_i64(*v as i64)
        }
        Some(v) => out.serialize_f64(*v),
        None => out.serialize_none(),
    }
}

impl Check {
    pub fn new(name: impl Into<String>, level: Level, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            level,
            detail: detail.into(),
            fix: None,
            evidence: None,
            remedy: None,
            tested_at: None,
        }
    }

    pub fn ok(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(name, Level::Ok, detail)
    }

    pub fn warn(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(name, Level::Warn, detail)
    }

    pub fn info(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(name, Level::Info, detail)
    }

    pub fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    pub fn evidence(mut self, evidence: Evidence) -> Self {
        self.evidence = Some(evidence);
        self
    }

    pub fn remedy(mut self, remedy: Remedy) -> Self {
        self.remedy = Some(remedy);
        self
    }

    /// A check pacer could not run: never a setup problem, never a reinstall suggestion.
    pub fn internal(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::warn(name, detail)
            .evidence(Evidence::Unverified)
            .remedy(remedies::internal())
    }
}

fn params(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn base(kind: Kind, label: &str) -> Remedy {
    Remedy {
        kind,
        label: label.to_owned(),
        op: None,
        params: None,
        consent: None,
        url: None,
        caption: None,
    }
}

const PRIVACY_FILES: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
const NOTIFICATIONS_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

/// Remedies name registered operations only; params never carry consent, `consent: true`
/// marks the operations that need it.
pub mod remedies {
    use super::*;

    pub fn update_files(agent: &str) -> Remedy {
        Remedy {
            op: Some("agent.connect".into()),
            params: params(json!({"agent": agent})),
            consent: Some(true),
            ..base(Kind::Auto, "Update files")
        }
    }

    pub fn review(agent: &str) -> Remedy {
        Remedy {
            op: Some("agent.preview".into()),
            params: params(json!({"agent": agent})),
            ..base(Kind::Review, "Review and fix")
        }
    }

    pub fn service(label: &str) -> Remedy {
        Remedy {
            op: Some("service.install".into()),
            consent: Some(true),
            ..base(Kind::Auto, label)
        }
    }

    pub fn privacy_settings() -> Remedy {
        Remedy {
            url: Some(PRIVACY_FILES.into()),
            ..base(Kind::User, "Open Privacy settings")
        }
    }

    pub fn allow_notifications() -> Remedy {
        Remedy {
            op: Some("notifications.request".into()),
            ..base(Kind::Auto, "Allow notifications")
        }
    }

    pub fn notification_settings(caption: &str) -> Remedy {
        Remedy {
            url: Some(NOTIFICATIONS_SETTINGS.into()),
            caption: Some(caption.into()),
            ..base(Kind::User, "Open Notification settings")
        }
    }

    pub fn test_notification() -> Remedy {
        Remedy {
            op: Some("notifications.test".into()),
            ..base(Kind::Auto, "Send test notification")
        }
    }

    pub fn agent(check: &str) -> Remedy {
        Remedy {
            op: Some("doctor.fix.delegate".into()),
            params: params(json!({"check": check, "scope": "fix"})),
            ..base(Kind::Agent, "Fix with agent")
        }
    }

    pub fn add_executor(account: &str) -> Remedy {
        base(Kind::User, &format!("Add an executor for {account}"))
    }

    pub fn internal() -> Remedy {
        Remedy {
            op: Some("service.install".into()),
            consent: Some(true),
            ..base(Kind::Internal, "Restart pacer service")
        }
    }
}

/// Every warning or failure gets exactly one remedy; passed and informational checks get none.
pub fn with_remedies(checks: Vec<Check>) -> Vec<Check> {
    checks
        .into_iter()
        .map(|mut check| {
            match check.level {
                Level::Warn | Level::Fail => {
                    if check.remedy.is_none() {
                        check.remedy = Some(remedies::agent(&check.name));
                    }
                }
                _ => check.remedy = None,
            }
            check
        })
        .collect()
}

fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./#-".contains(c));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The CLI command that performs a remedy, when one exists.
pub fn remedy_command(remedy: &Remedy) -> Option<String> {
    let param = |key: &str| {
        remedy
            .params
            .as_ref()
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
    };
    match remedy.op.as_deref() {
        Some("service.install") => Some(
            if remedy.kind == Kind::Internal {
                "pacer service restart"
            } else {
                "pacer service install"
            }
            .into(),
        ),
        Some("agent.preview" | "agent.connect") => {
            param("agent").map(|agent| format!("pacer install {}", quote(agent)))
        }
        Some(
            op @ ("doctor.fix.delegate"
            | "notifications.request"
            | "notifications.test"
            | "account.signin"),
        ) => {
            let params = Value::Object(remedy.params.clone().unwrap_or_default());
            Some(format!(
                "pacer api call {op} --params {}",
                quote(&pacer_js_json::stringify(&params))
            ))
        }
        _ => remedy
            .url
            .as_ref()
            .map(|url| format!("open {}", quote(url))),
    }
}

/// `renderDoctor`: one block per check, the fix and the command that performs the remedy.
pub fn render(checks: &[Check]) -> String {
    let mut out = String::new();
    for check in checks {
        let level = match check.level {
            Level::Fail => "FAIL",
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Info => "info",
        };
        out.push_str(&format!("[{level}] {}: {}\n", check.name, check.detail));
        if let Some(fix) = &check.fix {
            out.push_str(&format!("  fix: {fix}\n"));
        }
        let command = check.remedy.as_ref().and_then(remedy_command);
        if let Some(command) = command
            && check.fix.as_deref() != Some(command.as_str())
        {
            out.push_str(&format!("  run: {command}\n"));
        }
    }
    out
}
