//! Generated graph limits, ported from `src/workflow/generate.ts`.
use crate::{WorkflowError, schema::*, validate};
use pacer_config::yaml_value::Value as Y;
use std::collections::{HashMap, HashSet};

pub const MAX_ERRORS: usize = 32;

/// Generated human gates always belong to the person.
pub fn force_human_must(graph: &mut WorkflowDef) {
    for step in graph.steps.values_mut() {
        if let StepDef::Human(human) = step {
            human.decision = Decision::Must;
        }
    }
}

fn kind(step: &StepDef) -> Option<&str> {
    match step {
        StepDef::Agent(a) => a.kind.as_deref(),
        StepDef::Fanout(f) => Some(&f.each.kind),
        _ => None,
    }
}

fn reviewer(step: Option<&StepDef>) -> bool {
    matches!(step, Some(StepDef::Agent(a)) if a.role == Some(AgentRole::Reviewer))
}

fn predicate(text: &str) -> Option<HashSet<String>> {
    let text = text.trim();
    let pattern = regex::Regex::new(r"(?i)^kind\s+in\s*\[([^\]]*)\]$").ok()?;
    if let Some(c) = pattern.captures(text) {
        return Some(
            c[1].split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        );
    }
    let bare = regex::Regex::new(r"^[A-Za-z0-9_.-]+$").ok()?;
    bare.is_match(text)
        .then(|| HashSet::from([text.to_owned()]))
}

fn all_paths_reviewed(start: &str, graph: &WorkflowDef, adj: &HashMap<&str, Vec<&str>>) -> bool {
    fn visit<'a>(
        node: &'a str,
        graph: &WorkflowDef,
        adj: &HashMap<&str, Vec<&'a str>>,
        memo: &mut HashMap<String, bool>,
        visiting: &mut HashSet<String>,
    ) -> bool {
        if reviewer(graph.steps.get(node)) {
            return true;
        }
        if matches!(graph.steps.get(node), Some(StepDef::End {})) {
            return false;
        }
        if let Some(result) = memo.get(node) {
            return *result;
        }
        if !visiting.insert(node.to_owned()) {
            return true;
        }
        let next = adj.get(node).map(Vec::as_slice).unwrap_or_default();
        let result = !next.is_empty() && next.iter().all(|n| visit(n, graph, adj, memo, visiting));
        memo.insert(node.to_owned(), result);
        visiting.remove(node);
        result
    }
    let next = adj.get(start).map(Vec::as_slice).unwrap_or_default();
    !next.is_empty()
        && next
            .iter()
            .all(|n| visit(n, graph, adj, &mut HashMap::new(), &mut HashSet::new()))
}

pub fn runnable_count(graph: &WorkflowDef) -> usize {
    graph
        .steps
        .values()
        .filter(|s| !matches!(s, StepDef::End {}))
        .count()
}

/// Every violation is reported together, capped at 32 like TypeScript.
pub fn validate_generated(
    graph: &WorkflowDef,
    limits: &GenerateLimits,
    depth: u64,
) -> Vec<WorkflowError> {
    let raw = pacer_config::doc::parse_yaml_unique(&graph.to_json()).unwrap_or(Y::Null);
    let mut errors = validate::validate_workflow(&raw);
    let mut add = |path: String, message: String| errors.push(WorkflowError::new(path, message));
    for (id, step) in &graph.steps {
        if matches!(step, StepDef::Human(h) if h.approves.as_deref() == Some("publish")) {
            add(
                format!("steps.{id}.approves"),
                "a generated graph may not declare approves: publish".into(),
            );
        }
    }
    let max_depth = limits.max_depth.unwrap_or(2);
    if depth > max_depth {
        add(
            "limits.max_depth".into(),
            format!("generated depth {depth} exceeds max_depth {max_depth}"),
        );
    }
    if runnable_count(graph) == 0 || matches!(graph.steps.get(&graph.entry), Some(StepDef::End {}))
    {
        add(
            "steps".into(),
            "generated graph has no work (end-only / empty work is refused)".into(),
        );
    }
    let budget = validate::estimate_work_units(&raw);
    if budget > limits.max_steps as f64 {
        add(
            "steps".into(),
            format!(
                "too many steps: effective budget {budget} exceeds max_steps {}",
                limits.max_steps
            ),
        );
    }
    for (index, edge) in graph.edges.iter().enumerate() {
        if edge.max_loops.is_some_and(|n| n > limits.max_steps) {
            add(
                format!("edges[{index}].maxLoops"),
                format!(
                    "max_loops {} exceeds max_steps {}",
                    edge.max_loops.unwrap_or(0),
                    limits.max_steps
                ),
            );
        }
    }
    for (id, step) in &graph.steps {
        let ty = match step {
            StepDef::Agent(_) => "agent",
            StepDef::Human(_) => "human",
            StepDef::Fanout(_) => "fanout",
            StepDef::Generate(_) => "generate",
            StepDef::ChooseWorkflow(_) => "choose_workflow",
            StepDef::End {} => continue,
        };
        if !limits.step_types.iter().any(|s| s == ty) {
            add(
                format!("steps.{id}.type"),
                format!("step type '{ty}' is not allowed by limits.step_types"),
            );
        }
        if let StepDef::Agent(a) = step {
            if a.role == Some(AgentRole::Orchestrator) {
                add(
                    format!("steps.{id}.role"),
                    "role: orchestrator is not allowed in generated graphs".into(),
                );
            }
            if a.interactive == Some(true) {
                add(
                    format!("steps.{id}.interactive"),
                    "interactive is not allowed in generated graphs".into(),
                );
            }
            if a.role == Some(AgentRole::Reviewer) {
                if !matches!(&a.result, Some(StepResultSchema::Keys { required: Some(keys) }) if keys.iter().any(|k| k == "verdict"))
                {
                    add(format!("steps.{id}.result"), "role: reviewer must declare result.required including 'verdict' (reviewer criterion)".into());
                }
            } else if a.kind.as_ref().is_none_or(|k| k.is_empty()) {
                add(
                    format!("steps.{id}.kind"),
                    "kind is required for non-reviewer agent steps in generated graphs".into(),
                );
            }
        }
        if let Some(kind) = kind(step) {
            let path = if ty == "fanout" {
                format!("steps.{id}.each.kind")
            } else {
                format!("steps.{id}.kind")
            };
            if let Some(allowed) = &limits.kinds {
                if !allowed.iter().any(|k| k == kind) {
                    add(
                        path,
                        format!("kind '{kind}' is not allowed by limits.kinds"),
                    );
                }
            } else if !validate::KINDS.contains(&kind) {
                add(
                    path,
                    format!(
                        "unknown kind '{kind}' (allowed: {})",
                        validate::KINDS.join(", ")
                    ),
                );
            }
        }
        if let StepDef::Fanout(f) = step
            && f.branches.len() as u64 > limits.max_steps
        {
            add(
                format!("steps.{id}.branches"),
                format!(
                    "fanout branches {} exceed max_steps {}",
                    f.branches.len(),
                    limits.max_steps
                ),
            );
        }
    }
    let backs = validate::back_edge_indexes(&raw);
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (i, edge) in graph.edges.iter().enumerate() {
        if !backs.contains(&i) {
            adj.entry(&edge.from).or_default().push(&edge.to);
        }
    }
    if let Some(after) = &limits.require_after {
        for (pred, role) in after {
            if role != "reviewer" {
                continue;
            }
            let Some(kinds) = predicate(pred) else {
                add(
                    "limits.require_after".into(),
                    format!("unrecognized require_after predicate '{pred}'"),
                );
                continue;
            };
            for (id, step) in &graph.steps {
                if let Some(kind) = kind(step)
                    && kinds.contains(kind)
                    && !all_paths_reviewed(id, graph, &adj)
                {
                    add(
                        format!("steps.{id}"),
                        format!(
                            "require_after: step '{id}' (kind {kind}) has no following reviewer on every path"
                        ),
                    );
                }
            }
        }
    }
    if let Some(last) = &limits.require_last {
        let ends: Vec<_> = graph
            .steps
            .iter()
            .filter(|(_, s)| matches!(s, StepDef::End {}))
            .map(|(id, _)| id)
            .collect();
        let bad =
            ends.is_empty()
                || ends.iter().any(|end| {
                    graph.edges.iter().filter(|e| e.to == **end).any(|e| {
                        graph.steps.get(&e.from).and_then(kind) != Some(last.kind.as_str())
                    })
                });
        if bad {
            add(
                "steps".into(),
                format!(
                    "require_last: step before end must have kind '{}'",
                    last.kind
                ),
            );
        }
    }
    errors.truncate(MAX_ERRORS);
    errors
}

#[cfg(test)]
#[path = "generate/tests.rs"]
mod tests;
