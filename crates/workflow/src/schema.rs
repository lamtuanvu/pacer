//! The typed workflow definition: the six step types and edges. A stored definition (the
//! `def` column) reads into these types, and writes back byte for byte as the validator
//! stored it, so the engine pieces work on types, not on trees.
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepResultSchema {
    /// The frame-provided evidence shape.
    Evidence(Evidence),
    /// A light required-keys schema.
    Keys {
        #[serde(skip_serializing_if = "Option::is_none")]
        required: Option<Vec<String>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Evidence {
    Evidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceNeed {
    Browser,
    Desktop,
    Tui,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Difficulty {
    Simple,
    Standard,
    Complex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentRole {
    Orchestrator,
    Reviewer,
}

/// Who reviews a step's finished work: `person` leaves the verdict to the person alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewBy {
    Person,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentStep {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<AgentRole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interactive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<Difficulty>,
    /// When false the step never uses the run branch, when true it always does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<Vec<EvidenceNeed>>,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<StepResultSchema>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Must,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Single,
    Text,
    YesNo,
    ApproveRevise,
}

/// `link.canvas` names a canvas project (`cnv_...`, templates allowed) the question points at;
/// the frame only carries it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionLink {
    pub canvas: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    pub kind: QuestionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<QuestionLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HumanStep {
    pub decision: Decision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approves: Option<String>,
    pub question: Question,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FanoutEach {
    #[serde(rename = "type")]
    pub step_type: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<Difficulty>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<Vec<EvidenceNeed>>,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<StepResultSchema>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Join {
    Word(String),
    Quorum { quorum: u64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FanoutStep {
    pub branches: Vec<String>,
    pub each: FanoutEach,
    pub join: Join,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChooseWorkflowStep {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequireLast {
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GenerateLimits {
    pub step_types: Vec<String>,
    pub max_steps: u64,
    /// Nesting depth ceiling; 2 when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    /// Keys are kind predicates (`kind in [a, b]` or a bare kind); the value is `reviewer`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_after: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_last: Option<RequireLast>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GenerateStep {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub prompt: String,
    pub limits: GenerateLimits,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<Decision>,
    /// Failed validation attempts allowed before the step fails; 2 when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retries: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepDef {
    Agent(AgentStep),
    Human(HumanStep),
    Fanout(FanoutStep),
    ChooseWorkflow(ChooseWorkflowStep),
    Generate(GenerateStep),
    End {},
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeDef {
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(rename = "maxLoops", skip_serializing_if = "Option::is_none")]
    pub max_loops: Option<u64>,
}

/// Re-plan after a generated child step fails: `auto N then ask`, or always ask.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReplanPolicy {
    Ask(String),
    Auto { auto: u64, then: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestrator_turns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_turns: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkflowPolicy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replan: Option<ReplanPolicy>,
}

/// A validated workflow definition, as stored in `workflow_defs.def`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDef {
    pub id: String,
    pub version: u64,
    pub steps: IndexMap<String, StepDef>,
    pub edges: Vec<EdgeDef>,
    pub entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<WorkflowPolicy>,
}

/// Kinds that edit the tree by default. Research and `role: reviewer` stay off unless
/// `code: true`.
const CODE_KINDS: [&str; 10] = [
    "boilerplate",
    "tests",
    "rename",
    "migration",
    "feature",
    "debug",
    "refactor",
    "performance",
    "docs",
    "unfamiliar-code",
];

/// Whether an agent or fan-out step uses the run branch (`isCodeStep`).
pub fn is_code_step(kind: Option<&str>, role: Option<AgentRole>, code: Option<bool>) -> bool {
    if role.is_some() || code == Some(false) {
        return false;
    }
    if code == Some(true) {
        return true;
    }
    kind.is_some_and(|k| CODE_KINDS.contains(&k))
}

impl WorkflowDef {
    /// Reads a stored `def` column.
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The text the store keeps, in the key order the TypeScript store writes.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}
