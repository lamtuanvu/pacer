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
    let raw = parse_strategy_yaml(text, path)?;
    validate_yaml_strategy(&raw, path, name)
}

/// `Bun.YAML.parse` reads an empty or comment-only document as null, which the validator then
/// refuses as a top level that is not a mapping.
fn parse_strategy_yaml(text: &str, path: &Path) -> Result<crate::yaml_value::Value, StrategyError> {
    match parse_yaml_value(text) {
        Ok(raw) => Ok(raw),
        Err(e) if e.0 == "empty strategy document" => Ok(crate::yaml_value::Value::Null),
        Err(e) => Err(invalid(path, vec![format!("YAML syntax error: {e}")])),
    }
}

/// R1: a strategy name is `^[a-z0-9][a-z0-9-]{0,39}$`, so it can never name a path outside the
/// strategies directory.
pub fn valid_strategy_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// The file of a named strategy (`default` is `strategy.yaml`). The name must satisfy R1.
pub fn named_strategy_path(home: &Path, name: &str) -> Result<PathBuf, StrategyError> {
    if name == "default" {
        return Ok(home.join("strategy.yaml"));
    }
    let path = home.join("strategies").join(format!("{name}.yaml"));
    if !valid_strategy_name(name) {
        return Err(invalid(
            &path,
            vec![format!(
                "strategy name \"{name}\" must match ^[a-z0-9][a-z0-9-]{{0,39}}$"
            )],
        ));
    }
    Ok(path)
}

/// Refuse a named strategy file that is a symlink: a link could point out of the strategies
/// directory. `strategy.yaml` itself may be a link, as it always could.
pub(crate) fn refuse_symlinked_named(path: &Path, name: &str) -> Result<(), StrategyError> {
    if name != "default"
        && fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Err(invalid(
            path,
            vec![format!(
                "strategy \"{name}\" is a symbolic link; strategy files must be regular files"
            )],
        ));
    }
    Ok(())
}

/// Refuse a `strategies` directory that is a symlink (N17): `config.set` and `strategy save`
/// chmod it to 0700 and write below it, so a link would carry both out of the pacer home.
pub fn refuse_symlinked_dir(home: &Path) -> Result<(), StrategyError> {
    let dir = home.join("strategies");
    if fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(invalid(&dir, vec![SYMLINKED_DIR_PROBLEM.to_owned()]));
    }
    Ok(())
}

/// What a symlinked `strategies` directory is refused with.
pub const SYMLINKED_DIR_PROBLEM: &str = "the strategies directory is a symbolic link; it must be a real directory inside the pacer home";

pub fn strategy_path(home: &Path) -> Result<(PathBuf, String), StrategyError> {
    let active = home.join("active");
    let name = if active.exists() {
        fs::read_to_string(active)?.js_trim().to_owned()
    } else {
        String::new()
    };
    if name.is_empty() || name == "default" {
        Ok((home.join("strategy.yaml"), "default".into()))
    } else {
        let path = named_strategy_path(home, &name)?;
        refuse_symlinked_dir(home)?;
        refuse_symlinked_named(&path, &name)?;
        Ok((path, name))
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
    refuse_symlinked_dir(home)?;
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
pub fn provider_name(id: &str) -> String {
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
    // `default` lives outside the strategies directory, so it stays readable (and `strategy use
    // default` stays possible) while that directory is refused.
    if name != "default" && !list_strategies(home)?.iter().any(|n| n == name) {
        return Err(StrategyError::Other(format!("unknown strategy \"{name}\"")));
    }
    let path = named_strategy_path(home, name)?;
    refuse_symlinked_named(&path, name)?;
    let yaml = fs::read_to_string(&path)?;
    let raw = parse_strategy_yaml(&yaml, &path)?;
    let strategy = crate::strategy_validation::validate_strategy(&raw, &path, name)?;
    // Reading `default` must not depend on the active strategy being loadable.
    let active = match load_strategy(home) {
        Ok(loaded) => loaded["name"] == name,
        Err(_) if name == "default" => false,
        Err(error) => return Err(error),
    };
    Ok(json!({"yaml":yaml,"summary":summary_yaml(&strategy),"active":active}))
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
