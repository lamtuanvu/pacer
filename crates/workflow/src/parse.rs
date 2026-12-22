//! Loading a workflow file: YAML or JSON text in, a normalized definition (or a salvageable
//! one plus every shape error) out (`src/workflow/parse.ts`). Edge tuples like
//! `[from, to, "when", { max_loops: 2 }]` become edge objects and `entry` defaults to the
//! first key of `steps`.
use crate::shape::{WorkflowError, shape_errors};
use pacer_config::yaml_value::{Map, Value as Y};

/// What `parseWorkflow` returns when the text is a mapping.
pub struct Parsed {
    /// The clean definition when the shape is valid, the lenient salvage otherwise.
    pub def: Y,
    /// True when `def` passed the shape check (the typed definition TypeScript returns).
    pub clean: bool,
    pub errors: Vec<WorkflowError>,
}

fn has(map: &Map<String, Y>, key: &str) -> bool {
    map.contains_key(key)
}

/// `normalizeEdge`.
fn normalize_edge(edge: &Y) -> Y {
    match edge {
        Y::Array(items) => {
            let mut out = Map::new();
            if !items.is_empty() {
                out.insert("from".into(), items[0].clone());
            }
            if items.len() >= 2 {
                out.insert("to".into(), items[1].clone());
            }
            let third = items.get(2);
            let fourth = items.get(3);
            let options = match (fourth, third) {
                (Some(f), _) if f.as_object().is_some() => Some(f),
                (_, Some(t)) if t.as_object().is_some() => Some(t),
                _ => None,
            };
            let when = match third {
                Some(t) if t.as_object().is_some() => None,
                other => other,
            };
            if let Some(when) = when {
                out.insert("when".into(), when.clone());
            }
            if let Some(options) = options.and_then(Y::as_object) {
                let max = options.get("max_loops").or_else(|| options.get("maxLoops"));
                if let Some(max) = max {
                    out.insert("maxLoops".into(), max.clone());
                }
            }
            Y::Object(out)
        }
        Y::Object(map) if has(map, "max_loops") && !has(map, "maxLoops") => {
            let mut copy = map.clone();
            if let Some(max) = map.get("max_loops") {
                copy.insert("maxLoops".into(), max.clone());
            }
            Y::Object(copy)
        }
        other => other.clone(),
    }
}

/// `normalizeWorkflowObject`: the `entry` default, then the edges.
pub fn normalize_object(data: &Map<String, Y>) -> Map<String, Y> {
    let mut data = data.clone();
    if !has(&data, "entry")
        && let Some(Y::Object(steps)) = data.get("steps")
        && let Some(first) = steps.keys().next()
    {
        let first = first.clone();
        data.insert("entry".into(), Y::String(first));
    }
    if let Some(Y::Array(edges)) = data.get("edges") {
        let edges = edges.iter().map(normalize_edge).collect();
        data.insert("edges".into(), Y::Array(edges));
    }
    data
}

/// `salvageDef`: normalized but unchecked, so structural validation can still run.
fn salvage(data: &Map<String, Y>) -> Y {
    let steps = match data.get("steps") {
        Some(Y::Object(steps)) => Some(steps),
        _ => None,
    };
    let entry = match data.get("entry") {
        Some(Y::String(e)) => e.clone(),
        _ => steps
            .and_then(|s| s.keys().next().cloned())
            .unwrap_or_default(),
    };
    let mut out = Map::new();
    out.insert(
        "id".into(),
        Y::String(match data.get("id") {
            Some(Y::String(id)) => id.clone(),
            _ => String::new(),
        }),
    );
    out.insert(
        "version".into(),
        Y::Number(match data.get("version") {
            Some(Y::Number(n)) => *n,
            _ => 0.0,
        }),
    );
    out.insert(
        "steps".into(),
        steps.map_or_else(|| Y::Object(Map::new()), |s| Y::Object(s.clone())),
    );
    out.insert(
        "edges".into(),
        match data.get("edges") {
            Some(Y::Array(edges)) => Y::Array(edges.clone()),
            _ => Y::Array(Vec::new()),
        },
    );
    out.insert("entry".into(), Y::String(entry));
    Y::Object(out)
}

fn get<'a>(map: &'a Map<String, Y>, key: &str) -> Option<&'a Y> {
    map.get(key)
}

fn out_step(step: &Map<String, Y>) -> Y {
    let mut out = Map::new();
    let take = |out: &mut Map<String, Y>, from: &Map<String, Y>, keys: &[&str]| {
        for key in keys {
            if let Some(v) = from.get(*key) {
                out.insert((*key).to_owned(), v.clone());
            }
        }
    };
    match get(step, "type") {
        Some(Y::String(t)) if t == "human" => {
            out.insert("type".into(), Y::String("human".into()));
            out.insert(
                "decision".into(),
                get(step, "decision")
                    .cloned()
                    .unwrap_or_else(|| Y::String("must".into())),
            );
            take(&mut out, step, &["approves"]);
            if let Some(Y::Object(q)) = get(step, "question") {
                let mut question = Map::new();
                take(&mut question, q, &["text", "kind", "options", "link"]);
                out.insert("question".into(), Y::Object(question));
            }
        }
        Some(Y::String(t)) if t == "agent" => {
            take(
                &mut out,
                step,
                &[
                    "type",
                    "kind",
                    "role",
                    "interactive",
                    "difficulty",
                    "code",
                    "review",
                    "needs",
                    "prompt",
                    "result",
                ],
            );
        }
        Some(Y::String(t)) if t == "fanout" => {
            take(&mut out, step, &["type", "branches"]);
            if let Some(Y::Object(each)) = get(step, "each") {
                let mut e = Map::new();
                take(
                    &mut e,
                    each,
                    &[
                        "type",
                        "kind",
                        "difficulty",
                        "code",
                        "review",
                        "needs",
                        "prompt",
                        "result",
                    ],
                );
                out.insert("each".into(), Y::Object(e));
            }
            take(&mut out, step, &["join"]);
        }
        Some(Y::String(t)) if t == "choose_workflow" => take(&mut out, step, &["type", "from"]),
        Some(Y::String(t)) if t == "generate" => {
            take(&mut out, step, &["type", "role", "prompt"]);
            if let Some(Y::Object(l)) = get(step, "limits") {
                let mut limits = Map::new();
                take(
                    &mut limits,
                    l,
                    &[
                        "step_types",
                        "max_steps",
                        "max_depth",
                        "kinds",
                        "require_after",
                    ],
                );
                if let Some(Y::Object(last)) = get(l, "require_last") {
                    let mut kind = Map::new();
                    take(&mut kind, last, &["kind"]);
                    limits.insert("require_last".into(), Y::Object(kind));
                }
                out.insert("limits".into(), Y::Object(limits));
            }
            take(&mut out, step, &["approval", "retries"]);
        }
        _ => take(&mut out, step, &["type"]),
    }
    Y::Object(out)
}

fn out_edge(edge: &Map<String, Y>) -> Y {
    let mut out = Map::new();
    for key in ["from", "to", "when", "maxLoops"] {
        if let Some(v) = edge.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    Y::Object(out)
}

fn out_policy(policy: &Map<String, Y>) -> Y {
    let mut out = Map::new();
    if let Some(Y::Object(b)) = policy.get("budget") {
        let mut budget = Map::new();
        for key in ["orchestrator_turns", "message_turns"] {
            if let Some(v) = b.get(key) {
                budget.insert(key.to_owned(), v.clone());
            }
        }
        out.insert("budget".into(), Y::Object(budget));
    }
    if let Some(r) = policy.get("replan") {
        let value = match r {
            Y::Object(m) => {
                let mut replan = Map::new();
                for key in ["auto", "then"] {
                    if let Some(v) = m.get(key) {
                        replan.insert(key.to_owned(), v.clone());
                    }
                }
                Y::Object(replan)
            }
            other => other.clone(),
        };
        out.insert("replan".into(), value);
    }
    Y::Object(out)
}

/// The definition `checkWorkflowShape` builds from a document that passed the shape check.
fn build_def(data: &Map<String, Y>) -> Y {
    let mut out = Map::new();
    for key in ["id", "version"] {
        if let Some(v) = data.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    let mut steps = Map::new();
    if let Some(Y::Object(raw)) = data.get("steps") {
        for (id, step) in raw {
            if let Y::Object(step) = step {
                steps.insert(id.clone(), out_step(step));
            }
        }
    }
    let first = steps.keys().next().cloned().unwrap_or_default();
    out.insert("steps".into(), Y::Object(steps));
    let edges = match data.get("edges") {
        Some(Y::Array(edges)) => edges
            .iter()
            .filter_map(|e| e.as_object().map(out_edge))
            .collect(),
        _ => Vec::new(),
    };
    out.insert("edges".into(), Y::Array(edges));
    out.insert(
        "entry".into(),
        data.get("entry").cloned().unwrap_or(Y::String(first)),
    );
    for key in ["title", "inputs"] {
        if let Some(v) = data.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    if let Some(Y::Object(policy)) = data.get("policy") {
        out.insert("policy".into(), out_policy(policy));
    }
    Y::Object(out)
}

/// `checkWorkflowShape`: the typed definition only when the shape is clean.
pub(crate) fn check_shape(data: &Y) -> (Option<Y>, Vec<WorkflowError>) {
    let (errors, ok) = shape_errors(data);
    match (ok, data.as_object()) {
        (true, Some(map)) => (Some(build_def(map)), errors),
        _ => (None, errors),
    }
}

/// `parseWorkflow`. Text that is not a mapping has no definition, only its error.
pub fn parse_workflow(source: &str) -> Result<Parsed, Vec<WorkflowError>> {
    if let Some(text) = second_document(source) {
        return Err(vec![WorkflowError::new(
            "",
            format!("invalid YAML or JSON: {text}"),
        )]);
    }
    let value = match pacer_config::doc::parse_yaml_unique(source) {
        Ok(value) => value,
        // `yaml` reads an empty or comment-only document as null.
        Err(e) if e.0 == "empty strategy document" => Y::Null,
        Err(e) => {
            let text = tab_indent(source).unwrap_or(e.0);
            return Err(vec![WorkflowError::new(
                "",
                format!("invalid YAML or JSON: {text}"),
            )]);
        }
    };
    let Some(map) = value.as_object() else {
        return Err(vec![WorkflowError::new("", "workflow must be a mapping")]);
    };
    let normalized = normalize_object(map);
    let data = Y::Object(normalized.clone());
    match check_shape(&data) {
        (Some(def), _) => Ok(Parsed {
            def,
            clean: true,
            errors: Vec::new(),
        }),
        (None, errors) => Ok(Parsed {
            def: salvage(&normalized),
            clean: false,
            errors,
        }),
    }
}

/// The `yaml` package's context block: the line before, the line, then a caret at column 1.
fn context(lines: &[&str], index: usize) -> String {
    let mut out = String::new();
    if index > 0 {
        out.push_str(lines[index - 1]);
        out.push('\n');
    }
    out.push_str(lines[index]);
    out.push_str("\n^\n");
    out
}

/// A second `---` document, which `yaml` refuses to parse as one value.
fn second_document(source: &str) -> Option<String> {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut seen_content = false;
    for (i, raw) in lines.iter().enumerate() {
        let line = raw.trim_end_matches('\r');
        let marker = line == "---" || line.starts_with("--- ") || line.starts_with("---\t");
        if marker && seen_content {
            return Some(format!(
                "Source contains multiple documents; please use YAML.parseAllDocuments() at line {}, column 1:\n\n{}",
                i + 1,
                context(&lines, i)
            ));
        }
        let trimmed = line.trim();
        if !marker && !trimmed.is_empty() && !trimmed.starts_with('#') && !line.starts_with('%') {
            seen_content = true;
        }
        if marker && line.len() > 3 {
            seen_content = true;
        }
    }
    None
}

/// The `yaml` package's text for a tab in indentation, used only after the parser refused.
fn tab_indent(source: &str) -> Option<String> {
    let lines: Vec<&str> = source.split('\n').collect();
    for (i, raw) in lines.iter().enumerate() {
        let line = raw.trim_end_matches('\r');
        let indent: &str = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        if indent.contains('\t') && !line.trim().is_empty() && i > 0 {
            return Some(format!(
                "Tabs are not allowed as indentation at line {}, column 1:\n\n{}",
                i + 1,
                context(&lines, i)
            ));
        }
    }
    None
}
