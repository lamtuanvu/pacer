//! The typed strategy (design §3.1): what a valid `strategy.yaml` means, with every default applied.
//!
//! [`Strategy::load`] and [`Strategy::parse`] are the entry points; they run the whole validation
//! (R1-R7a, FIX1) and hand back a value that cannot hold an invalid setting. Sections owned by a
//! later slice (`hosts`, `plugins`, `dispatch`, `messaging`, `classifier`) stay validated JSON
//! until that slice types them. [`Strategy::value`] is the normalized document that the
//! untyped readers still take.
use crate::{
    execution::Execution,
    strategy::{StrategyError, strategy_path},
};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Planner {
    pub agent: String,
    pub account: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Usage {
    Quota,
    Metered,
    Reactive,
    Unmetered,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub name: String,
    pub model: Option<String>,
    pub kind: String,
    pub source: String,
    pub home: Option<String>,
    pub orca_account: Option<String>,
    pub usage: Usage,
    pub usage_source: String,
    pub quota_source: Option<String>,
    pub provider: Option<String>,
    pub weekly_usd: Option<f64>,
    pub weekly_tokens: Option<f64>,
    pub cooldown_s: f64,
    pub allow_paid: bool,
}

/// One runner: an agent on an account, locally or on a host.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Runner {
    pub id: String,
    pub name: String,
    pub host: Option<String>,
    pub agent: String,
    pub account: String,
    pub model: Option<String>,
    /// Declaration fields this crate does not model (`session`, `enabled`, `max_tasks`, `kinds`, ...).
    #[serde(flatten)]
    pub declared: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Policy {
    Priority,
    Even,
    BurnBeforeReset,
    CheapestFirst,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlannerProbe {
    Ask,
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountsMode {
    Spread,
    Fill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Balance {
    Off,
    LeastLoaded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TierFallback {
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pacing {
    pub policy: Policy,
    pub order: Vec<String>,
    pub planner_reserve: f64,
    pub planner_reserve_headroom: f64,
    pub planner_probe: PlannerProbe,
    pub ahead_threshold: f64,
    pub behind_threshold: f64,
    pub accounts: AccountsMode,
    pub fill_threshold: f64,
    pub balance: Balance,
    pub planner_tier_fallback: TierFallback,
}

/// A routing rule; `kinds` is `None` for the default rule (R4).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Route {
    pub kinds: Option<Vec<String>>,
    pub executors: Vec<String>,
}

/// The scalar fields the validator produces, as the wire shape names them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fields {
    name: String,
    planner: Planner,
    pacing: Pacing,
    routing: Vec<Route>,
    task_retention_days: f64,
}

/// A validated object of `T`, in document order.
fn each<T: serde::de::DeserializeOwned>(
    value: &Value,
    what: &str,
) -> Result<IndexMap<String, T>, StrategyError> {
    let model = |e: serde_json::Error| StrategyError::Other(format!("strategy model {what}: {e}"));
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, item)| Ok((key.clone(), T::deserialize(item).map_err(model)?)))
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Strategy {
    pub name: String,
    pub planner: Planner,
    pub accounts: IndexMap<String, Account>,
    pub runners: IndexMap<String, Runner>,
    /// Reference spellings (`work`, `local`) to canonical runner ids.
    pub runner_aliases: IndexMap<String, String>,
    pub pacing: Pacing,
    pub routing: Vec<Route>,
    pub execution: Execution,
    pub task_retention_days: u64,
    /// `terminal.open` after validation, when set.
    pub terminal_open: Option<String>,
    value: Value,
}

impl Strategy {
    /// The active strategy of `home` (R1): `strategies/<active>.yaml`, else `strategy.yaml`.
    pub fn load(home: &Path) -> Result<Self, StrategyError> {
        let (path, name) = strategy_path(home)?;
        let text = fs::read_to_string(&path).map_err(|e| missing_or_io(e, &path))?;
        Self::parse(&text, &path, &name)
    }

    /// Validates `text` as the strategy `name` read from `path`. Every problem is reported at once.
    pub fn parse(text: &str, path: &Path, name: &str) -> Result<Self, StrategyError> {
        Self::from_value(crate::strategy::parse_strategy(text, path, name)?)
    }

    /// Reads a document the validator produced.
    pub(crate) fn from_value(value: Value) -> Result<Self, StrategyError> {
        let fields: Fields = serde_json::from_value(value.clone())
            .map_err(|e| StrategyError::Other(format!("strategy model: {e}")))?;
        let terminal_open = value["terminal"]["open"].as_str().map(str::to_owned);
        Ok(Self {
            execution: Execution::from_validated(&value["execution"]),
            accounts: each(&value["accounts"], "accounts")?,
            runners: each(&value["runners"], "runners")?,
            runner_aliases: each(&value["runnerAliases"], "runnerAliases")?,
            task_retention_days: fields.task_retention_days as u64,
            name: fields.name,
            planner: fields.planner,
            pacing: fields.pacing,
            routing: fields.routing,
            terminal_open,
            value,
        })
    }

    /// The normalized document, for readers that still take untyped JSON.
    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn into_value(self) -> Value {
        self.value
    }

    /// The runner ids a task of `kind` may use: the first rule naming the kind, then the first
    /// default rule, then every runner (R4).
    pub fn routed(&self, kind: Option<&str>) -> Vec<&str> {
        let rule = kind
            .and_then(|kind| {
                self.routing.iter().find(|r| {
                    r.kinds
                        .as_ref()
                        .is_some_and(|k| k.iter().any(|k| k == kind))
                })
            })
            .or_else(|| self.routing.iter().find(|r| r.kinds.is_none()));
        match rule {
            Some(rule) => rule.executors.iter().map(String::as_str).collect(),
            None => self.runners.keys().map(String::as_str).collect(),
        }
    }
}

fn missing_or_io(error: io::Error, path: &Path) -> StrategyError {
    if error.kind() == io::ErrorKind::NotFound {
        StrategyError::Missing(PathBuf::from(path))
    } else {
        error.into()
    }
}
