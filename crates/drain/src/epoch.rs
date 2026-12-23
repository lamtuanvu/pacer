//! The inputs a routing decision was made from (`route-admission.ts`). A decision is stored
//! only while a fresh read gives the same epoch; a mismatch means "read again" (DROP5 bounds
//! the retries), and a stop is never overwritten.
use super::{DrainHost, error::DrainError};
use pacer_lifecycle::AdmissionState;
use pacer_routing::project::{Selection, project_selection};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Epoch {
    pub id: String,
    pub repo_key: String,
    pub rev: i64,
    pub brief_key: String,
    pub strategy_key: String,
    pub project_rev: Value,
    pub selection_key: String,
    pub needs: Vec<String>,
}

/// The needs of a step task (`toolRoute.needs`); an ordinary task has none.
pub(super) fn needs_of(task: &Value) -> Vec<String> {
    task["toolRoute"]["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str().map(str::to_owned))
        .collect()
}

fn brief_key(task: &Value) -> String {
    let brief = &task["brief"];
    json!({"goal": brief["goal"], "scope": brief["scope"], "context": brief["context"],
        "constraints": brief["constraints"], "acceptance": brief["acceptance"]})
    .to_string()
}

/// A stop wins over every admission write (`userStopped`: a `stopPending` that is not a deadline
/// counts only for a task with an executor provider).
pub(super) fn stopped(task: &Value) -> bool {
    task["state"] == "stopped"
        || (!task["executorProvider"].is_null()
            && task["executorProvider"] != false
            && task["stopPending"].is_object()
            && task["stopPending"]["reason"] != "deadline")
}

/// The epoch of `task` against this strategy and project policy, and the project selection.
pub(super) fn capture(
    task: &Value,
    strategy: &Value,
    projects: &Value,
    repo_key: &str,
) -> (Epoch, Option<Selection>) {
    let selection = project_selection(strategy, repo_key, projects);
    let epoch = Epoch {
        id: task["id"].as_str().unwrap_or("").to_owned(),
        repo_key: repo_key.to_owned(),
        rev: task["rev"].as_i64().unwrap_or(0),
        brief_key: brief_key(task),
        strategy_key: strategy.to_string(),
        project_rev: projects["projects"][repo_key]["rev"].clone(),
        selection_key: json!({"executors": selection.as_ref().map(|s| &s.executors),
            "references": selection.as_ref().map(|s| &s.references)})
        .to_string(),
        needs: needs_of(task),
    };
    (epoch, selection)
}

/// What a fresh read says about an epoch.
pub(super) enum Check {
    /// Still the same inputs; carries the task as read.
    Current(Box<Value>),
    /// Some input changed: read again.
    Changed,
    /// The task is stopped, gone or no longer waiting: nothing to write.
    Gone,
}

impl Epoch {
    pub fn check(
        &self,
        state: &mut AdmissionState,
        host: &dyn DrainHost,
    ) -> Result<Check, DrainError> {
        let Some(task) = state.read(&self.id)? else {
            return Ok(Check::Gone);
        };
        if stopped(&task) || task["state"] != "queued" {
            return Ok(Check::Gone);
        }
        let strategy = host.strategy()?;
        let projects = host.projects()?;
        let (live, _) = capture(&task, &strategy, &projects, &self.repo_key);
        Ok(if live == *self {
            Check::Current(Box::new(task))
        } else {
            Check::Changed
        })
    }
}
