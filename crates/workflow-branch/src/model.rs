//! Detached run/step inputs to this domain; the run owner decodes stored rows.
use serde_json::{Map, Value};
#[derive(Clone, Debug, Default)]
pub struct RunRow {
    pub id: String,
    pub workflow: String,
    pub version: i64,
    pub repo: String,
    pub brief: String,
    pub title: String,
    pub status: String,
    pub reason: Option<String>,
    pub loops: Map<String, Value>,
    pub rev: i64,
    pub created_at: f64,
    pub updated_at: f64,
    pub auto: Option<i64>,
    pub planner: Option<String>,
    pub orchestrator_task_id: Option<String>,
    pub session_id: Option<String>,
    pub budget: Option<String>,
    pub spent: Option<String>,
    pub next_wake_at: Option<f64>,
    pub orchestrator_state: Option<String>,
    pub parent_run_id: Option<String>,
    pub parent_step: Option<String>,
    pub strict_steps: Option<String>,
    pub pending_planner: Option<String>,
    pub step_mode: Option<String>,
    pub root_task_id: Option<String>,
    pub branch: Option<String>,
    pub base_ref: Option<String>,
    pub base_sha: Option<String>,
    pub publish_opt_in: Option<String>,
    pub pr_url: Option<String>,
    pub conflict: Option<String>,
    pub priority: Option<String>,
    pub paused_reason: Option<String>,
    pub last_seen_at: Option<f64>,
    pub summary: Option<String>,
    pub summary_at: Option<f64>,
    pub meaningful_at: Option<f64>,
    pub letter: Option<String>,
    pub entry_seed: Option<String>,
    pub origin: Option<String>,
    pub project_key: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StepKey {
    pub run_id: String,
    pub step_id: String,
    pub attempt: i64,
    pub branch: String,
}
#[derive(Clone, Debug)]
pub struct StepRow {
    pub key: StepKey,
    pub task_id: Option<String>,
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    pub advanced_at: Option<f64>,
    pub trigger: Option<String>,
}
impl RunRow {
    pub fn is_terminal(&self) -> bool {
        RUN_TERMINAL.contains(&self.status.as_str())
    }
    pub fn paused(&self) -> Option<&str> {
        self.paused_reason.as_deref().filter(|p| {
            matches!(
                *p,
                "pacing: strict" | "pacing: emergency" | "budget" | "person"
            )
        })
    }
    pub fn priority(&self) -> &str {
        match self.priority.as_deref() {
            Some(p @ ("urgent" | "background" | "normal")) => p,
            _ => "normal",
        }
    }
}
pub const RUN_TERMINAL: [&str; 3] = ["done", "failed", "stopped"];
pub const SETTLE_STATES: [&str; 4] = ["done", "failed", "stopped", "limit"];
impl StepRow {
    pub fn branch(&self) -> Option<&str> {
        Some(self.key.branch.as_str()).filter(|b| !b.is_empty())
    }
}
