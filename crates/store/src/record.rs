//! The typed task record (design §3.3).
//!
//! Only the fields every stored record has are typed; everything else, known
//! or not, round-trips through `extra` unchanged, so a record written by any
//! TypeScript release (or a later Rust slice) reads and writes back without
//! losing a field. Numbers that TypeScript may write as integers or doubles
//! stay [`Number`]s, so their JSON form does not change either.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// A stored task state. The visible state can differ: a stored `running` task
/// with an unanswered question is shown as `needs_input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Done,
    Partial,
    Failed,
    Limit,
    Stopped,
    NeedsInput,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Limit => "limit",
            Self::Stopped => "stopped",
            Self::NeedsInput => "needs_input",
        }
    }
    /// Settled states, including `needs_input` (TypeScript `TERMINAL_STATES`).
    pub fn settled(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Brief {
    pub repo: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub started_at: Number,
    pub ended_at: Number,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: String,
    pub rev: i64,
    pub state: TaskState,
    pub created_at: Number,
    pub brief: Brief,
    pub attempts: Vec<Attempt>,
    /// Every other field, kept verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl TaskRecord {
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        serde_json::from_value(value)
    }
    pub fn to_value(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }
    /// An untyped field, from `extra`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.extra.get(key)
    }
    pub fn settled_at(&self) -> Option<f64> {
        self.get("settledAt").and_then(Value::as_f64)
    }
    pub fn archived(&self) -> bool {
        crate::task::truthy(self.get("archived"))
    }
}

#[cfg(test)]
#[path = "record/tests.rs"]
mod tests;
