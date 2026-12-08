//! Strategy reads. This module does not register API ops.

use crate::doc::parse_yaml_value;
use pacer_foundation::js_semantics::JsTrim;
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
pub enum StrategyError {
    #[error("no strategy found at {0}")]
    Missing(PathBuf),
    #[error("invalid strategy {path}:\n{message}")]
    Invalid {
        path: PathBuf,
        problems: Vec<String>,
        message: String,
    },
    /// A legacy `providers:` strategy (R7a): refused, never converted.
    #[error("invalid strategy {}:\n  - {LEGACY_PROBLEM}", .0.display())]
    Legacy(PathBuf),
    #[error("{0}")]
    Other(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What a legacy `providers:` strategy fails with.
pub const LEGACY_PROBLEM: &str = "the legacy `providers:` schema is no longer supported";
/// The hint that goes with it (R7a).
pub const LEGACY_HINT: &str =
    "Run `pacer config migrate` with the last TypeScript release, then retry.";

impl StrategyError {
    /// The hint an operation reply carries for this error, if it has one.
    pub fn hint(&self) -> Option<&'static str> {
        matches!(self, Self::Legacy(_)).then_some(LEGACY_HINT)
    }
}

/// A strategy that does not load is the caller's input to fix (`invalid_input`, with the
/// migration hint for the legacy schema); a missing file or an I/O failure is internal.
impl From<StrategyError> for pacer_foundation::api::CoreError {
    fn from(error: StrategyError) -> Self {
        use pacer_foundation::api::Code;
        let code = match error {
            StrategyError::Legacy(_) | StrategyError::Invalid { .. } => Code::InvalidInput,
            _ => Code::Internal,
        };
        let out = Self::new(code, error.to_string());
        match error.hint() {
            Some(hint) => out.hint(hint),
            None => out,
        }
    }
}

pub(crate) fn invalid(path: &Path, problems: Vec<String>) -> StrategyError {
    let message = problems
        .iter()
        .map(|p| format!("  - {p}"))
        .collect::<Vec<_>>()
        .join("\n");
    StrategyError::Invalid {
        path: path.to_path_buf(),
        problems,
        message,
    }
}
pub fn validate_strategy(raw: &Value, path: &Path, name: &str) -> Result<Value, StrategyError> {
    validate_yaml_strategy(&crate::yaml_value::Value::from(raw), path, name)
}
pub(crate) fn validate_yaml_strategy(
    raw: &crate::yaml_value::Value,
    path: &Path,
    name: &str,
) -> Result<Value, StrategyError> {
    crate::strategy_validation::validate_strategy(raw, path, name).map(|v| v.to_json())
}

/// `validateStrategy(Bun.YAML.parse(text), path)` for strategy text not yet written.
pub fn validate_strategy_text(text: &str, path: &Path) -> Result<Value, StrategyError> {
    parse_strategy(text, path, "default")
}

/// `validateStrategy(Bun.YAML.parse(text), path, name)` for text already read.
pub fn parse_strategy(text: &str, path: &Path, name: &str) -> Result<Value, StrategyError> {
    let raw = parse_yaml_value(text)
        .map_err(|e| invalid(path, vec![format!("YAML syntax error: {e}")]))?;
    validate_yaml_strategy(&raw, path, name)
}

pub fn strategy_path(home: &Path) -> Result<(PathBuf, String), StrategyError> {
    let active = home.join("active");
    let name = if active.exists() {
        fs::read_to_string(active)?.js_trim().to_owned()
    } else {
        String::new()
    };
    if name.is_empty() {
        Ok((home.join("strategy.yaml"), "default".into()))
    } else {
        Ok((home.join("strategies").join(format!("{name}.yaml")), name))
    }
}
pub fn load_strategy(home: &Path) -> Result<Value, StrategyError> {
    let (path, name) = strategy_path(home)?;
    let text = fs::read_to_string(&path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            StrategyError::Missing(path.clone())
        } else {
            e.into()
        }
    })?;
    parse_strategy(&text, &path, &name)
}
/// `dispatchConfigSchema.parse({})`: the dispatcher configuration without a strategy override.
pub fn default_dispatch_config() -> Value {
    crate::sections::dispatch(&crate::yaml_value::Value::from(&json!({})))
        .map_or(Value::Null, |config| config.to_json())
}
/// `parseMessagingConfig(undefined)`: the messaging configuration without a strategy override.
pub fn default_messaging_config() -> Value {
    crate::sections::messaging(&crate::yaml_value::Value::from(&json!({})))
        .map_or(Value::Null, |config| config.to_json())
}
pub fn list_strategies(home: &Path) -> Result<Vec<String>, StrategyError> {
    let mut names = vec!["default".to_owned()];
    match fs::read_dir(home.join("strategies")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_file()
                    && let Some(name) = entry
                        .file_name()
                        .to_str()
                        .and_then(|n| n.strip_suffix(".yaml"))
                    && name != "default"
                {
                    names.push(name.into());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    names[1..].sort();
    Ok(names)
}
fn provider_name(id: &str) -> String {
    match id {
        "claude-code" => "Claude".into(),
        "codex" => "Codex".into(),
        "cursor" => "Cursor".into(),
        "grok" => "Grok Build".into(),
        "agy" => "Antigravity".into(),
        "byteplus" => "BytePlus".into(),
        "local" => "Local".into(),
        "opencode" => "OpenCode".into(),
        _ => {
            let mut c = id.chars();
            c.next().map_or_else(String::new, |x| {
                x.to_uppercase().collect::<String>() + c.as_str()
            })
        }
    }
}
/// `displayName(id)` (`src/render/accounts.ts`) for a well-formed runner id.
pub fn display_name(id: &str) -> String {
    let (agent, account) = id.split_once('#').map_or((id, None), |(a, b)| (a, Some(b)));
    if agent == "opencode" {
        return account.map_or_else(|| provider_name(agent), provider_name);
    }
    if let Some(account) = account {
        return format!(
            "{} ({account})",
            if agent == "claude-code" {
                "Claude Code".into()
            } else {
                provider_name(agent)
            }
        );
    }
    provider_name(agent)
}
pub(crate) fn summary_yaml(strategy: &crate::yaml_value::Value) -> String {
    let planner = strategy["planner"]["agent"].as_str().unwrap_or("");
    let first = strategy["pacing"]["order"].as_array().and_then(|a| {
        a.iter()
            .filter_map(crate::yaml_value::Value::as_str)
            .find(|id| *id != planner)
    });
    let prefix = first.map_or_else(
        || "Configured executors".into(),
        |id| format!("{} first", display_name(id)),
    );
    let mut out = format!(
        "{prefix}, {} keeps {}%",
        display_name(planner),
        strategy["pacing"]["plannerReserve"].string()
    );
    if strategy["pacing"]["policy"] != "priority" {
        out.push_str(&format!(
            "; {} policy",
            strategy["pacing"]["policy"].as_str().unwrap_or("")
        ));
    }
    out
}
pub fn show_strategy(home: &Path, name: &str) -> Result<Value, StrategyError> {
    if !list_strategies(home)?.iter().any(|n| n == name) {
        return Err(StrategyError::Other(format!("unknown strategy \"{name}\"")));
    }
    let path = if name == "default" {
        home.join("strategy.yaml")
    } else {
        home.join("strategies").join(format!("{name}.yaml"))
    };
    let yaml = fs::read_to_string(&path)?;
    let raw = parse_yaml_value(&yaml)
        .map_err(|e| invalid(&path, vec![format!("YAML syntax error: {e}")]))?;
    let strategy = crate::strategy_validation::validate_strategy(&raw, &path, name)?;
    Ok(
        json!({"yaml":yaml,"summary":summary_yaml(&strategy),"active":load_strategy(home)?["name"] == name}),
    )
}
pub fn list_strategy_reads(home: &Path) -> Result<Value, StrategyError> {
    let mut out = Vec::new();
    for name in list_strategies(home)? {
        match show_strategy(home,&name) {
        Ok(show) => { let yaml = show["yaml"].as_str().unwrap_or(""); let first = yaml.strip_prefix('#').and_then(|s| s.lines().next()).map(str::trim).unwrap_or("");
            let description = if first.to_ascii_lowercase().starts_with("pacer starter strategy") {""} else {first};
            out.push(json!({"name":name,"active":show["active"],"summary":show["summary"],"description":description})); },
        Err(_) => out.push(json!({"name":name,"active":false,"summary":"Invalid or missing strategy","description":""})),
    }
    }
    Ok(json!(out))
}
