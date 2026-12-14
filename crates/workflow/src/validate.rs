//! Static validation of a workflow definition on top of the shape checks
//! (`src/workflow/validate.ts`): edges must point at existing steps, `when` clauses must
//! parse, an `end` must be reachable from the entry, and every back edge must declare
//! `maxLoops`. All errors are reported at once and nothing is stored when any fires.
use crate::condition::parse_condition;
use crate::js::{number_text, to_js_string, utf16_len};
use crate::parse::{check_shape, parse_workflow};
use crate::shape::WorkflowError;
use pacer_config::yaml_value::{Map, Value as Y};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// The task kinds the dispatcher knows (`KINDS`).
pub const KINDS: [&str; 11] = [
    "boilerplate",
    "tests",
    "docs",
    "rename",
    "migration",
    "feature",
    "debug",
    "refactor",
    "performance",
    "unfamiliar-code",
    "research",
];

static STEP_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_-]+$").unwrap_or_else(|e| panic!("step id pattern: {e}"))
});

fn check_task_kind(path: String, kind: Option<&Y>, errors: &mut Vec<WorkflowError>) {
    let Some(kind) = kind else { return };
    if matches!(kind, Y::Null) {
        return;
    }
    if let Y::String(k) = kind
        && KINDS.contains(&k.as_str())
    {
        return;
    }
    errors.push(WorkflowError::new(
        path,
        format!(
            "unknown kind '{}' (allowed: {})",
            to_js_string(kind),
            KINDS.join(", ")
        ),
    ));
}

struct Candidate<'a> {
    from: &'a str,
    to: &'a str,
    when: Option<&'a Y>,
    index: usize,
}

/// Edges usable for endpoint and `when` checks: mappings with string endpoints.
fn candidates(edges: &[Y]) -> Vec<Candidate<'_>> {
    edges
        .iter()
        .enumerate()
        .filter_map(|(index, raw)| {
            let map = raw.as_object()?;
            match (map.get("from"), map.get("to")) {
                (Some(Y::String(from)), Some(Y::String(to))) => Some(Candidate {
                    from,
                    to,
                    when: map.get("when"),
                    index,
                }),
                _ => None,
            }
        })
        .collect()
}

fn steps_of(def: &Map<String, Y>) -> Option<&Map<String, Y>> {
    match def.get("steps") {
        Some(Y::Object(steps)) => Some(steps),
        _ => None,
    }
}

fn edges_of(def: &Map<String, Y>) -> &[Y] {
    match def.get("edges") {
        Some(Y::Array(edges)) => edges,
        _ => &[],
    }
}

/// A back edge and the nodes on the cycle it closes.
struct BackEdge {
    index: usize,
    cycle: HashSet<String>,
}

#[derive(Default)]
struct Dfs<'a> {
    stack: Vec<&'a str>,
    on_stack: HashSet<&'a str>,
    visited: HashSet<&'a str>,
    out: Vec<BackEdge>,
}

impl<'a> Dfs<'a> {
    /// One search from `root`, iterative so a long chain cannot exhaust the stack.
    fn run(&mut self, root: &'a str, adjacency: &HashMap<&'a str, Vec<(&'a str, usize)>>) {
        let mut frames: Vec<(&'a str, usize)> = vec![(root, 0)];
        self.stack.push(root);
        self.on_stack.insert(root);
        while let Some(frame) = frames.last_mut() {
            let node = frame.0;
            let successors = adjacency.get(node).map_or(&[][..], Vec::as_slice);
            if let Some(&(to, index)) = successors.get(frame.1) {
                frame.1 += 1;
                if self.on_stack.contains(to) {
                    let start = self.stack.iter().position(|n| *n == to).unwrap_or(0);
                    self.out.push(BackEdge {
                        index,
                        cycle: self.stack[start..]
                            .iter()
                            .map(|n| (*n).to_owned())
                            .collect(),
                    });
                } else if !self.visited.contains(to) {
                    self.stack.push(to);
                    self.on_stack.insert(to);
                    frames.push((to, 0));
                }
            } else {
                self.stack.pop();
                self.on_stack.remove(node);
                self.visited.insert(node);
                frames.pop();
            }
        }
    }
}

/// Depth-first search over usable edges, successors in edge order: an edge is a back edge
/// when its target is on the stack at the moment it is followed (self-loops count). The
/// search starts at `entry`, then every step it did not visit, in step order.
fn back_edges(def: &Map<String, Y>) -> Vec<BackEdge> {
    let names: Vec<&str> =
        steps_of(def).map_or_else(Vec::new, |s| s.keys().map(String::as_str).collect());
    let known: HashSet<&str> = names.iter().copied().collect();
    let mut adjacency: HashMap<&str, Vec<(&str, usize)>> = HashMap::new();
    for c in candidates(edges_of(def)) {
        if known.contains(c.from) && known.contains(c.to) {
            adjacency.entry(c.from).or_default().push((c.to, c.index));
        }
    }
    let mut dfs = Dfs::default();
    if let Some(Y::String(entry)) = def.get("entry")
        && let Some(entry) = known.get(entry.as_str())
    {
        dfs.run(entry, &adjacency);
    }
    for name in &names {
        if !dfs.visited.contains(name) {
            dfs.run(name, &adjacency);
        }
    }
    dfs.out
}

fn truthy(value: &Y) -> bool {
    match value {
        Y::Null => false,
        Y::Bool(b) => *b,
        Y::Number(n) => *n != 0.0 && !n.is_nan(),
        Y::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Work units for one step: a fanout counts as its branch count, others as 1.
fn step_work_units(def: &Map<String, Y>, id: &str) -> f64 {
    let Some(step) = steps_of(def).and_then(|s| s.get(id)) else {
        return 0.0;
    };
    if !truthy(step) {
        return 0.0;
    }
    let Some(map) = step.as_object() else {
        return 1.0;
    };
    match map.get("type") {
        Some(Y::String(t)) if t == "end" => 0.0,
        Some(Y::String(t)) if t == "fanout" => {
            let len = match map.get("branches") {
                Some(Y::Array(items)) => items.len() as f64,
                Some(Y::String(s)) => utf16_len(s) as f64,
                Some(Y::Object(o)) => match o.get("length") {
                    Some(Y::Number(n)) if !n.is_nan() => *n,
                    _ => 1.0,
                },
                _ => 1.0,
            };
            len.max(1.0)
        }
        _ => 1.0,
    }
}

/// Uncapped descendant budget: every non-end step once, plus `maxLoops * cycle work units`
/// for each back edge, plus retries slack.
fn estimate_descendant_budget(def: &Map<String, Y>) -> f64 {
    let ids: Vec<&String> = steps_of(def).map_or_else(Vec::new, |s| s.keys().collect());
    let base: f64 = ids.iter().map(|id| step_work_units(def, id)).sum();
    let mut loop_extra = 0.0;
    for back in back_edges(def) {
        let max_loops = match edges_of(def)
            .get(back.index)
            .and_then(Y::as_object)
            .and_then(|e| e.get("maxLoops"))
        {
            Some(Y::Number(n)) if n.is_finite() => *n,
            _ => 0.0,
        };
        let units: f64 = back.cycle.iter().map(|id| step_work_units(def, id)).sum();
        loop_extra += max_loops * units;
    }
    base + loop_extra + (ids.len() as f64).max(10.0)
}

/// Work units without the retry slack, for generated graph limits.
pub fn estimate_work_units(raw: &Y) -> f64 {
    raw.as_object().map_or(0.0, |def| {
        let count = steps_of(def).map_or(0, |s| s.len());
        estimate_descendant_budget(def) - (count as f64).max(10.0)
    })
}

/// Back edges excluded from generated reviewer paths.
pub fn back_edge_indexes(raw: &Y) -> HashSet<usize> {
    raw.as_object().map_or_else(HashSet::new, |def| {
        back_edges(def).into_iter().map(|b| b.index).collect()
    })
}

fn is_end(steps: &Map<String, Y>, id: &str) -> bool {
    steps
        .get(id)
        .and_then(Y::as_object)
        .is_some_and(|s| matches!(s.get("type"), Some(Y::String(t)) if t == "end"))
}

/// `validateWorkflow` over a definition tree (clean, or the lenient salvage).
pub fn validate_workflow(def: &Y) -> Vec<WorkflowError> {
    let mut errors = check_shape(def).1;
    let Some(def) = def.as_object() else {
        return errors;
    };
    let empty = Map::new();
    let steps = steps_of(def).unwrap_or(&empty);
    let cands = candidates(edges_of(def));

    for c in &cands {
        for (field, name) in [("from", c.from), ("to", c.to)] {
            if !steps.contains_key(name) {
                errors.push(WorkflowError::new(
                    format!("edges[{}].{field}", c.index),
                    format!("unknown step '{name}'"),
                ));
            }
        }
        if let Some(Y::String(when)) = c.when
            && let Err(message) = parse_condition(when)
        {
            errors.push(WorkflowError::new(
                format!("edges[{}].when", c.index),
                message,
            ));
        }
    }

    let names: Vec<&String> = steps.keys().collect();
    if names.is_empty() {
        errors.push(WorkflowError::new(
            "steps",
            "a workflow needs at least one step",
        ));
        return errors;
    }
    let entry: &str = match def.get("entry") {
        Some(Y::String(e)) if steps.contains_key(e) => e,
        _ => names[0],
    };
    if let Some(Y::String(e)) = def.get("entry")
        && !e.is_empty()
        && !steps.contains_key(e)
    {
        errors.push(WorkflowError::new("entry", format!("unknown step '{e}'")));
    }

    for (id, value) in steps {
        if utf16_len(id) > 48 {
            errors.push(WorkflowError::new(
                format!("steps.{id}"),
                format!("step id '{id}' is longer than 48 characters"),
            ));
        }
        if !STEP_ID.is_match(id) {
            errors.push(WorkflowError::new(
                format!("steps.{id}"),
                format!("step id '{id}' must match ^[A-Za-z0-9_-]+$"),
            ));
        }
        let Some(value) = value.as_object() else {
            continue;
        };
        let step_type = match value.get("type") {
            Some(Y::String(t)) => t.as_str(),
            _ => "",
        };
        if step_type == "fanout" {
            check_fanout(id, value, &mut errors);
        }
        if step_type != "end" && !cands.iter().any(|c| c.from == id) {
            errors.push(WorkflowError::new(
                format!("steps.{id}"),
                format!("step {id} has no outgoing edge"),
            ));
        }
        if step_type == "choose_workflow" && cands.iter().filter(|c| c.from == id).count() != 1 {
            errors.push(WorkflowError::new(
                format!("steps.{id}"),
                format!("choose_workflow step {id} must have exactly one outgoing edge"),
            ));
        }
        if step_type == "agent" {
            check_task_kind(format!("steps.{id}.kind"), value.get("kind"), &mut errors);
        }
        if step_type == "fanout"
            && let Some(Y::Object(each)) = value.get("each")
        {
            check_task_kind(
                format!("steps.{id}.each.kind"),
                each.get("kind"),
                &mut errors,
            );
        }
        if step_type == "generate"
            && let Some(Y::Object(limits)) = value.get("limits")
            && let Some(Y::Array(kinds)) = limits.get("kinds")
        {
            for (i, kind) in kinds.iter().enumerate() {
                check_task_kind(
                    format!("steps.{id}.limits.kinds[{i}]"),
                    Some(kind),
                    &mut errors,
                );
            }
        }
        if step_type == "human"
            && matches!(value.get("approves"), Some(Y::String(a)) if a == "publish")
        {
            let must = match value.get("decision") {
                None => true,
                Some(Y::String(d)) => d == "must",
                Some(_) => false,
            };
            if !must {
                errors.push(WorkflowError::new(
                    format!("steps.{id}.approves"),
                    "approves: publish requires decision: must",
                ));
            }
            let kind_ok = value
                .get("question")
                .and_then(Y::as_object)
                .and_then(|q| q.get("kind"))
                .is_some_and(
                    |k| matches!(k, Y::String(k) if k == "yes_no" || k == "approve_revise"),
                );
            if !kind_ok {
                errors.push(WorkflowError::new(
                    format!("steps.{id}.question.kind"),
                    "approves: publish requires question.kind yes_no or approve_revise",
                ));
            }
        }
    }

    let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
    for c in &cands {
        if steps.contains_key(c.from) && steps.contains_key(c.to) {
            adjacency.entry(c.from).or_default().push(c.to);
        }
    }
    let mut reachable: Vec<&str> = vec![entry];
    let mut seen: HashSet<&str> = HashSet::from([entry]);
    let mut head = 0;
    while head < reachable.len() {
        let node = reachable[head];
        head += 1;
        for next in adjacency.get(node).map_or(&[][..], Vec::as_slice) {
            if seen.insert(next) {
                reachable.push(next);
            }
        }
    }
    if !reachable.iter().any(|id| is_end(steps, id)) {
        errors.push(WorkflowError::new(
            "steps",
            format!("no end step is reachable from '{entry}'"),
        ));
    }

    let mut flagged = HashSet::new();
    for back in back_edges(def) {
        if !flagged.insert(back.index) {
            continue;
        }
        let loops = edges_of(def)
            .get(back.index)
            .and_then(Y::as_object)
            .and_then(|e| e.get("maxLoops"));
        let ok =
            matches!(loops, Some(Y::Number(n)) if n.fract() == 0.0 && n.is_finite() && *n >= 1.0);
        if !ok {
            errors.push(WorkflowError::new(
                format!("edges[{}]", back.index),
                "back edge needs max_loops",
            ));
        }
    }

    let estimate = estimate_descendant_budget(def);
    if estimate > 1000.0 {
        errors.push(WorkflowError::new(
            "steps",
            format!(
                "descendant budget estimate {} exceeds cap 1000",
                number_text(estimate)
            ),
        ));
    }
    errors
}

fn check_fanout(id: &str, value: &Map<String, Y>, errors: &mut Vec<WorkflowError>) {
    let branches: &[Y] = match value.get("branches") {
        Some(Y::Array(items)) => items,
        _ => &[],
    };
    let mut seen = HashSet::new();
    let mut named = 0usize;
    for (index, branch) in branches.iter().enumerate() {
        let Y::String(branch) = branch else { continue };
        named += 1;
        if utf16_len(branch) > 48 {
            errors.push(WorkflowError::new(
                format!("steps.{id}.branches[{index}]"),
                format!("branch name '{branch}' is longer than 48 characters"),
            ));
        }
        if !seen.insert(branch.as_str()) {
            errors.push(WorkflowError::new(
                format!("steps.{id}.branches[{index}]"),
                format!("duplicate branch name '{branch}'"),
            ));
        }
    }
    if named > 0
        && let Some(Y::Object(join)) = value.get("join")
        && let Some(Y::Number(quorum)) = join.get("quorum")
        && *quorum > named as f64
    {
        errors.push(WorkflowError::new(
            format!("steps.{id}.join"),
            format!(
                "join quorum {} is greater than the branch count {named}",
                number_text(*quorum)
            ),
        ));
    }
}

/// What `workflow.validate` and `workflow.add` run: parse, structural validation, and the
/// de-duplicated error list. `def` is the typed definition when the text parsed clean.
pub struct Checked {
    pub def: Option<Y>,
    pub errors: Vec<WorkflowError>,
}

/// `definitionErrors` in `src/api/ops-workflow.ts`.
pub fn check_source(source: &str) -> Checked {
    let parsed = match parse_workflow(source) {
        Ok(parsed) => parsed,
        Err(errors) => return Checked { def: None, errors },
    };
    let mut seen = HashSet::new();
    let all = parsed
        .errors
        .into_iter()
        .chain(validate_workflow(&parsed.def))
        .filter(|e| seen.insert((e.path.clone(), e.message.clone())))
        .collect();
    Checked {
        def: parsed.clean.then_some(parsed.def),
        errors: all,
    }
}
