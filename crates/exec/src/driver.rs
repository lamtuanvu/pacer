//! The `AgentDriver` trait and its event types (design §3.6).
//!
//! A driver speaks one harness protocol over the agent's stdin and stdout. It
//! never owns the pipes: the wrapper does, so a service restart never closes
//! them. `decode` is a pure fold over journal lines, so a restarted service
//! rebuilds its view by replaying the journal.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("{0}")]
    Protocol(String),
    #[error("the agent closed its output")]
    Closed,
    #[error("timed out waiting for the agent")]
    Timeout,
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
}

/// Which way a journal line travelled, relative to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    /// Written to the agent's stdin.
    In,
    /// Emitted by the agent on stdout.
    Out,
}

/// One `protocol.jsonl` line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalLine {
    pub seq: u64,
    pub dir: Dir,
    /// Unix milliseconds.
    pub at: u64,
    pub msg: Value,
}

/// A driver's folded view of a journal. Opaque to everyone else; checkpointed
/// as JSON, so it must stay small.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DriverState(pub Value);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub id: String,
}

/// A driver-defined handle for the turn in flight (may be empty).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRef {
    pub id: String,
}

/// The agent's request id as it appeared on the wire (number or string).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestId(pub Value);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnInput {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub value: Value,
}

/// What a driver may do to the agent while it is the wrapper's guest. Every
/// message is journaled in both directions.
pub trait Channel {
    /// Write one JSON message as one line to the agent's stdin.
    fn write(&mut self, msg: &Value) -> Result<(), AdapterError>;
    /// The next JSON message from the agent, or `None` on timeout.
    fn read(&mut self, timeout: Duration) -> Result<Option<Value>, AdapterError>;
    /// A fresh JSON-RPC id or control `request_id` for a message the wrapper
    /// itself originates (`w-<n>`). The service uses `s-<n>`, so they never
    /// collide.
    fn next_id(&mut self) -> String;
}

pub use pacer_hooks::{DriverLaunch, LaunchMode, PermissionProfile};

/// The profile as stored in `launch.json`. Only the autonomous profile runs
/// through the wrapper (Ask is a direct launch, no wrapper or journal), and an
/// Ask grant must never reach disk, so no other form parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileRecord {
    Autonomous,
}

impl ProfileRecord {
    pub fn profile(self) -> PermissionProfile {
        PermissionProfile::Autonomous
    }

    pub fn launch(self) -> DriverLaunch {
        DriverLaunch::autonomous()
    }

    /// The record of a profile; `None` for anything that must not be stored.
    pub fn of(profile: &PermissionProfile) -> Option<Self> {
        matches!(profile, PermissionProfile::Autonomous).then_some(Self::Autonomous)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskView {
    pub id: String,
    pub brief: String,
    pub cwd: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunnerSpec {
    pub executor: String,
    pub model: Option<String>,
    pub account_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct AttemptPlan {
    pub attempt: u32,
    pub session: SessionSpec,
    pub launch: DriverLaunch,
}

/// Whether the harness session is created or resumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum SessionSpec {
    New { id: Option<String> },
    Resume { id: String },
}

#[derive(Debug, Clone, Default)]
pub struct HarnessProbe {
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    Yes,
    No(String),
}

/// What the driver wants run: argv, extra env and profile. The service writes
/// the storable part into `launch.json` (see [`ProfileRecord`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchSpec {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub profile: PermissionProfile,
    pub session: SessionSpec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressKind {
    Text,
    Tool,
    Plan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestKind {
    Permission,
    Question,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TurnStatus {
    Completed,
    Interrupted,
    Failed { category: String, text: String },
    Refused,
    MaxTokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Coverage {
    Measured,
    Partial,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    /// Structured native refusal; the consumer must match the requested resume id.
    ResumeRefused {
        session_id: String,
    },
    SessionStarted {
        id: String,
        model: Option<String>,
        capabilities: Vec<String>,
    },
    Progress {
        kind: ProgressKind,
    },
    Request {
        id: RequestId,
        kind: RequestKind,
        summary: String,
    },
    RequestResolved {
        id: RequestId,
    },
    Usage {
        tokens: BTreeMap<String, u64>,
        cost: Option<f64>,
        coverage: Coverage,
    },
    Retry {
        category: String,
        delay_ms: u64,
    },
    TurnEnded {
        status: TurnStatus,
        final_text: Option<String>,
    },
    /// Something to show the operator that is neither progress nor a request
    /// for the human: an `anomaly` (a request the profile says cannot arrive,
    /// such as a Codex approval under `never`) or `drift` (a request type the
    /// driver does not know). The journal keeps the request and its answer.
    Warning {
        category: String,
        text: String,
    },
}

pub trait AgentDriver: Send + Sync {
    fn id(&self) -> DriverId;
    fn supports(&self, r: &RunnerSpec, probe: &HarnessProbe) -> Support;
    fn launch(
        &self,
        t: &TaskView,
        r: &RunnerSpec,
        a: &AttemptPlan,
    ) -> Result<LaunchSpec, AdapterError>;
    /// The handshake. Runs in the wrapper, through the journaling channel.
    fn open(&self, ch: &mut dyn Channel, s: &LaunchSpec) -> Result<SessionRef, AdapterError>;
    fn send_turn(
        &self,
        ch: &mut dyn Channel,
        s: &SessionRef,
        input: &TurnInput,
    ) -> Result<TurnRef, AdapterError>;
    fn answer(&self, ch: &mut dyn Channel, req: &RequestId, a: &Answer)
    -> Result<(), AdapterError>;
    fn interrupt(&self, ch: &mut dyn Channel, t: &TurnRef) -> Result<(), AdapterError>;
    /// End input; the wrapper closes the agent's stdin right after.
    fn close(&self, ch: &mut dyn Channel);
    /// A pure fold of one journal line into the state, returning what it
    /// means. Must not fail: an unknown line yields no events.
    fn decode(&self, line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent>;
    /// An answer to a permission request that the wrapper can give without
    /// the service. `None` means "leave it to the service".
    fn respond_static(&self, msg: &Value, p: &PermissionProfile) -> Option<Value>;
}

/// The drivers a wrapper binary was built with. The CLI passes one in.
#[derive(Clone, Default)]
pub struct Drivers(Vec<Arc<dyn AgentDriver>>);

impl Drivers {
    pub fn new() -> Self {
        Self::default()
    }

    /// The drivers every build carries. Release builds carry none until the
    /// `pacer-agents` crate lands; the scripted fake driver exists only under
    /// `test-seams`.
    pub fn builtin() -> Self {
        #[allow(unused_mut)]
        let mut drivers = Self::new();
        #[cfg(feature = "test-seams")]
        drivers.register(Arc::new(crate::fake::FakeDriver));
        drivers
    }

    pub fn register(&mut self, driver: Arc<dyn AgentDriver>) {
        self.0.push(driver);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentDriver>> {
        self.0.iter().find(|d| d.id().0 == id).cloned()
    }
}
