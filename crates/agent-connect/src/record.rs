//! `install-manifest.json`: what was installed per planner, as `src/install/manifest.ts`.
//! Unknown fields survive a read and write, so a newer or older writer's data is not lost.
use crate::undo::UndoOp;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

fn secs<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let n = serde_json::Number::deserialize(d)?;
    n.as_i64()
        .or_else(|| n.as_f64().map(|f| f.floor() as i64))
        .ok_or_else(|| serde::de::Error::custom("invalid time"))
}

fn opt_secs<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<serde_json::Number>::deserialize(d)?
        .and_then(|n| n.as_i64().or_else(|| n.as_f64().map(|f| f.floor() as i64))))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Managed {
    pub schema: u32,
    pub hash: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    /// `created`, `edited` or `moved`.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
    #[serde(default)]
    pub undo: Vec<UndoOp>,
    #[serde(default, rename = "afterHash", skip_serializing_if = "Option::is_none")]
    pub after_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<Managed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotFile {
    pub path: String,
    #[serde(
        default,
        rename = "beforeHash",
        skip_serializing_if = "Option::is_none"
    )]
    pub before_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<usize>,
    #[serde(rename = "afterHash")]
    pub after_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UndoSnapshot {
    #[serde(deserialize_with = "secs")]
    pub at: i64,
    pub revision: String,
    pub size: usize,
    pub files: Vec<SnapshotFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandUndo {
    pub undo: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannerRecord {
    pub planner: String,
    #[serde(rename = "installedAt", deserialize_with = "secs")]
    pub installed_at: i64,
    #[serde(rename = "pacerArgv")]
    pub pacer_argv: Vec<String>,
    #[serde(default)]
    pub files: Vec<FileChange>,
    #[serde(default)]
    pub commands: Vec<CommandUndo>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, rename = "configEnv", skip_serializing_if = "Option::is_none")]
    pub config_env: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<Value>,
    #[serde(
        default,
        rename = "undoConnect",
        skip_serializing_if = "Option::is_none"
    )]
    pub undo_connect: Option<UndoSnapshot>,
    #[serde(
        default,
        rename = "undoneAt",
        deserialize_with = "opt_secs",
        skip_serializing_if = "Option::is_none"
    )]
    pub undone_at: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PlannerRecord {
    pub fn new(planner: &str, now: i64, pacer_argv: &[String]) -> Self {
        Self {
            planner: planner.to_string(),
            installed_at: now,
            pacer_argv: pacer_argv.to_vec(),
            files: vec![],
            commands: vec![],
            notes: vec![],
            mcp: None,
            account: None,
            folder: None,
            config_env: None,
            integration: None,
            undo_connect: None,
            undone_at: None,
            extra: Map::new(),
        }
    }
}

/// The manifest keeps other planners' records as plain values: they are not this call's to interpret.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub planners: Map<String, Value>,
    pub extra: Map<String, Value>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            planners: Map::new(),
            extra: Map::new(),
        }
    }
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        let mut doc: Map<String, Value> = serde_json::from_str(text)?;
        let planners = match doc.remove("planners") {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        doc.remove("version");
        Ok(Self {
            planners,
            extra: doc,
        })
    }

    pub fn record(&self, key: &str) -> Result<Option<PlannerRecord>, serde_json::Error> {
        self.planners
            .get(key)
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
    }

    pub fn set(&mut self, key: &str, record: &PlannerRecord) {
        if let Ok(v) = serde_json::to_value(record) {
            self.planners.insert(key.to_string(), v);
        }
    }

    /// `JSON.stringify({version: 1, planners}, null, 2) + "\n"`.
    pub fn render(&self) -> String {
        let mut doc = Map::new();
        doc.insert("version".into(), Value::from(1));
        doc.insert("planners".into(), Value::Object(self.planners.clone()));
        for (k, v) in &self.extra {
            doc.insert(k.clone(), v.clone());
        }
        let mut value = Value::Object(doc);
        crate::jsonc::normalize(&mut value);
        serde_json::to_string_pretty(&value).unwrap_or_default() + "\n"
    }
}
