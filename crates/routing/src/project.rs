//! Project selection and policy errors (R19, FIX3; `src/engine/project-routing.ts`,
//! `src/core/project-policy.ts`).
//!
//! A policy is strict once any project names executors. An unverifiable repository identity
//! under a strict policy is `invalid_input`; a forbidden requested executor is `not_allowed`.
use serde_json::{Value, json};

/// A project's executors, resolved against the strategy.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    pub repo_key: String,
    pub rev: Value,
    /// The references as the policy file writes them.
    pub references: Value,
    /// Runner ids, in the policy's order.
    pub executors: Vec<String>,
}

impl Selection {
    /// The `{repoKey, rev, references, executors}` shape older callers pass around.
    pub fn to_json(&self) -> Value {
        json!({"repoKey": self.repo_key, "rev": self.rev, "references": self.references,
            "executors": self.executors})
    }

    /// The `policy` block of a route reply.
    pub fn policy(&self) -> Value {
        json!({"source": "project", "repoKey": self.repo_key, "rev": self.rev,
            "executors": self.references})
    }

    /// FIX3: the reason a runner outside the selection is excluded.
    pub fn exclusion_reason(&self) -> String {
        format!("project policy ({})", self.repo_key)
    }
}

/// `resolveProjectSelection`: `None` when the project names no executors.
pub fn project_selection(strategy: &Value, key: &str, projects: &Value) -> Option<Selection> {
    let entry = &projects["projects"][key];
    let references = entry["executors"].as_array()?;
    let runners = strategy["runners"].as_object()?;
    let executors = references
        .iter()
        .map(|reference| {
            runners
                .values()
                .find(|r| {
                    reference.as_str()
                        == Some(&format!(
                            "{}#{}@{}",
                            r["agent"].as_str().unwrap_or(""),
                            r["account"].as_str().unwrap_or(""),
                            r["host"].as_str().unwrap_or("local")
                        ))
                })
                .and_then(|r| r["id"].as_str())
                .map(str::to_owned)
                .or_else(|| reference.as_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .collect();
    Some(Selection {
        repo_key: key.to_owned(),
        rev: entry["rev"].clone(),
        references: Value::Array(references.clone()),
        executors,
    })
}

/// A project naming its executors makes the policy strict.
pub fn policy_is_strict(projects: &Value) -> bool {
    projects["projects"]
        .as_object()
        .is_some_and(|projects| projects.values().any(|p| !p["executors"].is_null()))
}

/// A refusal of the routing layer: the code, message and hint `CoreError` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    pub code: PolicyCode,
    pub message: String,
    pub hint: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCode {
    InvalidInput,
    NotAllowed,
}

/// `requirePolicyIdentity`.
pub fn require_policy_identity(
    identity_unverified: bool,
    projects: &Value,
) -> Result<(), PolicyError> {
    if identity_unverified && policy_is_strict(projects) {
        return Err(PolicyError {
            code: PolicyCode::InvalidInput,
            message: "Cannot establish repository identity for project routing".into(),
            hint: "Restore Git access and retry; project policy cannot safely fall back to global routing.",
        });
    }
    Ok(())
}

/// `requireProjectExecutor`: applies at delegate and at drain.
pub fn require_project_executor(
    selection: Option<&Selection>,
    executor: Option<&str>,
) -> Result<(), PolicyError> {
    if let (Some(selection), Some(executor)) = (selection, executor.filter(|e| !e.is_empty()))
        && !selection.executors.iter().any(|e| e == executor)
    {
        return Err(PolicyError {
            code: PolicyCode::NotAllowed,
            message: format!(
                "{executor} is forbidden by project policy for {}",
                selection.repo_key
            ),
            hint: "Choose an allowed executor or edit the project strategy.",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn strategy() -> Value {
        json!({"runners": {
            "claude-code": {"id": "claude-code", "agent": "claude-code", "account": "claude"},
            "codex": {"id": "codex", "agent": "codex", "account": "codex"}}})
    }

    #[test]
    fn selection_resolves_references_to_runner_ids() {
        let projects =
            json!({"projects": {"github.com/a/b": {"rev": 3, "executors": ["codex#codex@local"]}}});
        let selection =
            project_selection(&strategy(), "github.com/a/b", &projects).expect("strict");
        assert_eq!(selection.executors, vec!["codex"]);
        assert_eq!(
            selection.exclusion_reason(),
            "project policy (github.com/a/b)"
        );
        assert_eq!(
            selection.policy()["executors"],
            json!(["codex#codex@local"])
        );
        assert!(project_selection(&strategy(), "other", &projects).is_none());
    }

    #[test]
    fn strict_policy_refuses_an_unverified_identity_and_a_forbidden_executor() {
        let projects = json!({"projects": {"k": {"rev": 1, "executors": ["codex#codex@local"]}}});
        let open = json!({"projects": {"k": {"rev": 1, "executors": null}}});
        let error = require_policy_identity(true, &projects).expect_err("strict");
        assert_eq!(error.code, PolicyCode::InvalidInput);
        assert_eq!(
            error.message,
            "Cannot establish repository identity for project routing"
        );
        assert!(require_policy_identity(true, &open).is_ok());
        assert!(require_policy_identity(false, &projects).is_ok());
        let selection = project_selection(&strategy(), "k", &projects);
        let error = require_project_executor(selection.as_ref(), Some("claude-code"))
            .expect_err("forbidden");
        assert_eq!(error.code, PolicyCode::NotAllowed);
        assert_eq!(
            error.message,
            "claude-code is forbidden by project policy for k"
        );
        assert!(require_project_executor(selection.as_ref(), Some("codex")).is_ok());
        assert!(require_project_executor(None, Some("claude-code")).is_ok());
    }
}
