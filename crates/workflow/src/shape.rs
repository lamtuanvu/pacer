//! Shape checks of a workflow definition with the issue text and order of the TypeScript
//! zod 4 schemas (`src/workflow/schema.ts`): strict objects, a union that keeps the one
//! option that failed only on a check, and `continue` flags that stop later checks.
use crate::js::number_text;
use pacer_config::yaml_value::{Map, Value as Y};

/// One validation error, as clients show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowError {
    pub path: String,
    pub message: String,
}

impl WorkflowError {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Seg {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct Issue {
    path: Vec<Seg>,
    message: String,
    /// zod's `continue`: later checks still run after an issue that sets it.
    cont: bool,
    /// An `unrecognized_keys` issue carries every extra key.
    keys: Option<Vec<String>>,
}

pub(crate) const STEP_TYPES: [&str; 6] = [
    "agent",
    "human",
    "fanout",
    "choose_workflow",
    "generate",
    "end",
];

/// Collects issues at a path.
#[derive(Default)]
pub(crate) struct Out {
    path: Vec<Seg>,
    issues: Vec<Issue>,
}

impl Out {
    fn push(&mut self, message: impl Into<String>, cont: bool) {
        self.issues.push(Issue {
            path: self.path.clone(),
            message: message.into(),
            cont,
            keys: None,
        });
    }
    fn at<R>(&mut self, seg: Seg, run: impl FnOnce(&mut Self) -> R) -> R {
        self.path.push(seg);
        let result = run(self);
        self.path.pop();
        result
    }
    fn key<R>(&mut self, key: &str, run: impl FnOnce(&mut Self) -> R) -> R {
        self.at(Seg::Key(key.to_owned()), run)
    }
    fn aborted_since(&self, start: usize) -> bool {
        self.issues[start..].iter().any(|i| !i.cont)
    }
    fn fork(&self) -> Self {
        Self {
            path: self.path.clone(),
            issues: Vec::new(),
        }
    }
}

fn received(value: Option<&Y>) -> String {
    match value {
        None => "undefined".into(),
        Some(Y::Null) => "null".into(),
        Some(Y::Bool(_)) => "boolean".into(),
        Some(Y::Number(n)) if n.is_nan() => "NaN".into(),
        Some(Y::Number(n)) if n.is_infinite() => {
            if *n > 0.0 { "Infinity" } else { "-Infinity" }.into()
        }
        Some(Y::Number(_)) => "number".into(),
        Some(Y::String(_)) => "string".into(),
        Some(Y::Array(_)) => "array".into(),
        Some(Y::Object(_)) => "object".into(),
    }
}

fn invalid_type(o: &mut Out, expected: &str, value: Option<&Y>) {
    o.push(
        format!(
            "Invalid input: expected {expected}, received {}",
            received(value)
        ),
        false,
    );
}

/// `z.string()` with `.min(1)`; `optional` accepts an absent value only.
fn string_min1(o: &mut Out, value: Option<&Y>, optional: bool) {
    match value {
        None if optional => {}
        Some(Y::String(text)) => {
            if text.is_empty() {
                o.push("Too small: expected string to have >=1 characters", true);
            }
        }
        other => {
            invalid_type(o, "string", other);
            // zod's min check also runs on values that have a length.
            if matches!(other, Some(Y::Array(a)) if a.is_empty()) {
                o.push("Too small: expected array to have >=1 items", true);
            }
        }
    }
}

/// `z.string().min(1).max(max)`; zod checks the length in UTF-16 units.
fn string_min1_max(o: &mut Out, value: Option<&Y>, max: usize) {
    string_min1(o, value, false);
    if let Some(Y::String(text)) = value
        && text.encode_utf16().count() > max
    {
        o.push(
            &format!("Too big: expected string to have <={max} characters"),
            true,
        );
    }
}

/// `z.number().int().min(min)`.
fn int_min(o: &mut Out, value: Option<&Y>, min: f64, optional: bool) {
    let n = match value {
        None if optional => return,
        Some(Y::Number(n)) if n.is_finite() => *n,
        other => return invalid_type(o, "number", other),
    };
    if n.fract() != 0.0 {
        return o.push("Invalid input: expected int, received number", false);
    }
    if n.abs() > 9_007_199_254_740_991.0 {
        if n > 0.0 {
            o.push("Too big: expected int to be <=9007199254740991", true);
        } else {
            o.push("Too small: expected int to be >=-9007199254740991", true);
        }
    }
    if n < min {
        o.push(
            format!("Too small: expected number to be >={}", number_text(min)),
            true,
        );
    }
}

fn bool_(o: &mut Out, value: Option<&Y>, optional: bool) {
    match value {
        None if optional => {}
        Some(Y::Bool(_)) => {}
        other => invalid_type(o, "boolean", other),
    }
}

fn enum_(o: &mut Out, value: Option<&Y>, options: &[&str], optional: bool) {
    match value {
        None if optional => {}
        Some(Y::String(s)) if options.contains(&s.as_str()) => {}
        _ => {
            let list = options
                .iter()
                .map(|o| format!("\"{o}\""))
                .collect::<Vec<_>>()
                .join("|");
            o.push(format!("Invalid option: expected one of {list}"), false);
        }
    }
}

fn literal(o: &mut Out, value: Option<&Y>, expected: &str, optional: bool) {
    match value {
        None if optional => {}
        Some(Y::String(s)) if s == expected => {}
        _ => o.push(format!("Invalid input: expected \"{expected}\""), false),
    }
}

/// `z.array(item)` with an optional `.min(1)`.
fn array(
    o: &mut Out,
    value: Option<&Y>,
    optional: bool,
    min1: bool,
    mut item: impl FnMut(&mut Out, Option<&Y>),
) {
    let items = match value {
        None if optional => return,
        Some(Y::Array(items)) => items,
        other => {
            invalid_type(o, "array", other);
            if min1 && matches!(other, Some(Y::String(t)) if t.is_empty()) {
                o.push("Too small: expected string to have >=1 characters", true);
            }
            return;
        }
    };
    let start = o.issues.len();
    for (i, entry) in items.iter().enumerate() {
        o.at(Seg::Index(i), |o| item(o, Some(entry)));
    }
    if min1 && items.is_empty() && !o.aborted_since(start) {
        o.push("Too small: expected array to have >=1 items", true);
    }
}

/// `z.record(z.string(), item)`.
fn record(
    o: &mut Out,
    value: Option<&Y>,
    optional: bool,
    mut item: impl FnMut(&mut Out, Option<&Y>),
) {
    let map = match value {
        None if optional => return,
        Some(Y::Object(map)) => map,
        other => return invalid_type(o, "record", other),
    };
    for (key, entry) in map {
        o.key(key, |o| item(o, Some(entry)));
    }
}

/// `z.strictObject`: the shape runs in key order, then every extra key is one issue.
/// Returns the issue index the object started at, or `None` when the type check failed.
fn strict(
    o: &mut Out,
    value: Option<&Y>,
    optional: bool,
    known: &[&str],
    body: impl FnOnce(&mut Out, &Map<String, Y>),
) -> Option<usize> {
    let map = match value {
        None if optional => return None,
        Some(Y::Object(map)) => map,
        other => {
            invalid_type(o, "object", other);
            return None;
        }
    };
    let start = o.issues.len();
    body(o, map);
    let extra: Vec<String> = map
        .keys()
        .filter(|k| !known.contains(&k.as_str()))
        .cloned()
        .collect();
    if !extra.is_empty() {
        o.issues.push(Issue {
            path: o.path.clone(),
            message: String::new(),
            cont: true,
            keys: Some(extra),
        });
    }
    Some(start)
}

/// A zod union: success when an option has no issue, the one option that failed only on
/// continuing checks when exactly one did, `Invalid input` otherwise.
fn union(o: &mut Out, options: &[&dyn Fn(&mut Out)]) {
    let mut results = Vec::new();
    for option in options {
        let mut forked = o.fork();
        option(&mut forked);
        if forked.issues.is_empty() {
            return;
        }
        results.push(forked.issues);
    }
    let mut live = results
        .into_iter()
        .filter(|issues| issues.iter().all(|i| i.cont));
    match (live.next(), live.next()) {
        (Some(only), None) => o.issues.extend(only),
        _ => o.push("Invalid input", false),
    }
}

fn get<'a>(map: &'a Map<String, Y>, key: &str) -> Option<&'a Y> {
    map.get(key)
}

fn step_result(o: &mut Out, value: Option<&Y>, optional: bool) {
    if value.is_none() && optional {
        return;
    }
    union(
        o,
        &[&|o| literal(o, value, "evidence", false), &|o| {
            strict(o, value, false, &["required"], |o, map| {
                o.key("required", |o| {
                    array(o, get(map, "required"), true, false, |o, v| {
                        if !matches!(v, Some(Y::String(_))) {
                            invalid_type(o, "string", v);
                        }
                    });
                });
            });
        }],
    );
}

fn needs(o: &mut Out, value: Option<&Y>) {
    array(o, value, true, true, |o, v| {
        enum_(o, v, &["browser", "desktop", "tui"], false);
    });
}

const KNOWN_AGENT: [&str; 10] = [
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
];
const DIFFICULTY: [&str; 3] = ["simple", "standard", "complex"];

fn agent_step(o: &mut Out, value: &Y) {
    let start = strict(o, Some(value), false, &KNOWN_AGENT, |o, m| {
        o.key("type", |o| literal(o, get(m, "type"), "agent", false));
        o.key("kind", |o| string_min1(o, get(m, "kind"), true));
        o.key("role", |o| {
            enum_(o, get(m, "role"), &["orchestrator", "reviewer"], true)
        });
        o.key("interactive", |o| bool_(o, get(m, "interactive"), true));
        o.key("difficulty", |o| {
            enum_(o, get(m, "difficulty"), &DIFFICULTY, true)
        });
        o.key("code", |o| bool_(o, get(m, "code"), true));
        o.key("review", |o| literal(o, get(m, "review"), "person", true));
        o.key("needs", |o| needs(o, get(m, "needs")));
        o.key("prompt", |o| string_min1(o, get(m, "prompt"), false));
        o.key("result", |o| step_result(o, get(m, "result"), true));
    });
    // The refinement runs only while no issue has stopped the checks.
    let (Some(start), Some(m)) = (start, value.as_object()) else {
        return;
    };
    if o.aborted_since(start) {
        return;
    }
    let role = match get(m, "role") {
        Some(Y::String(r)) => Some(r.as_str()),
        _ => None,
    };
    if matches!(get(m, "interactive"), Some(Y::Bool(true))) && role != Some("orchestrator") {
        o.key("interactive", |o| {
            o.push("interactive is only valid with role: orchestrator", true)
        });
    }
    let kind_empty = match get(m, "kind") {
        None => true,
        Some(Y::String(k)) => k.is_empty(),
        _ => false,
    };
    if role != Some("orchestrator") && role != Some("reviewer") && kind_empty {
        o.key("kind", |o| {
            o.push(
                "kind is required for agent steps without role: orchestrator or reviewer",
                true,
            )
        });
    }
}

fn human_step(o: &mut Out, value: &Y) {
    strict(
        o,
        Some(value),
        false,
        &["type", "decision", "approves", "question"],
        |o, m| {
            o.key("type", |o| literal(o, get(m, "type"), "human", false));
            o.key("decision", |o| {
                enum_(o, get(m, "decision"), &["must", "auto"], true)
            });
            o.key("approves", |o| {
                literal(o, get(m, "approves"), "publish", true)
            });
            o.key("question", |o| {
                strict(
                    o,
                    get(m, "question"),
                    false,
                    &["text", "kind", "options", "link"],
                    |o, q| {
                        o.key("text", |o| string_min1(o, get(q, "text"), false));
                        o.key("kind", |o| {
                            enum_(
                                o,
                                get(q, "kind"),
                                &["single", "text", "yes_no", "approve_revise"],
                                false,
                            )
                        });
                        o.key("options", |o| {
                            array(o, get(q, "options"), true, false, |o, v| {
                                string_min1(o, v, false)
                            });
                        });
                        o.key("link", |o| {
                            if let Some(link) = get(q, "link") {
                                strict(o, Some(link), false, &["canvas"], |o, l| {
                                    o.key("canvas", |o| {
                                        string_min1_max(o, get(l, "canvas"), 256);
                                    });
                                });
                            }
                        });
                    },
                );
            });
        },
    );
}

fn fanout_step(o: &mut Out, value: &Y) {
    strict(
        o,
        Some(value),
        false,
        &["type", "branches", "each", "join"],
        |o, m| {
            o.key("type", |o| literal(o, get(m, "type"), "fanout", false));
            o.key("branches", |o| {
                array(o, get(m, "branches"), false, true, |o, v| {
                    string_min1(o, v, false)
                });
            });
            o.key("each", |o| {
                strict(
                    o,
                    get(m, "each"),
                    false,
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
                    |o, e| {
                        o.key("type", |o| literal(o, get(e, "type"), "agent", false));
                        o.key("kind", |o| string_min1(o, get(e, "kind"), false));
                        o.key("difficulty", |o| {
                            enum_(o, get(e, "difficulty"), &DIFFICULTY, true)
                        });
                        o.key("code", |o| bool_(o, get(e, "code"), true));
                        o.key("review", |o| literal(o, get(e, "review"), "person", true));
                        o.key("needs", |o| needs(o, get(e, "needs")));
                        o.key("prompt", |o| string_min1(o, get(e, "prompt"), false));
                        o.key("result", |o| step_result(o, get(e, "result"), true));
                    },
                );
            });
            o.key("join", |o| {
                let join = get(m, "join");
                union(
                    o,
                    &[
                        &|o| literal(o, join, "all", false),
                        &|o| literal(o, join, "any", false),
                        &|o| literal(o, join, "settled", false),
                        &|o| {
                            strict(o, join, false, &["quorum"], |o, q| {
                                o.key("quorum", |o| int_min(o, get(q, "quorum"), 1.0, false));
                            });
                        },
                    ],
                );
            });
        },
    );
}

fn choose_step(o: &mut Out, value: &Y) {
    strict(o, Some(value), false, &["type", "from"], |o, m| {
        o.key("type", |o| {
            literal(o, get(m, "type"), "choose_workflow", false)
        });
        o.key("from", |o| {
            array(o, get(m, "from"), true, false, |o, v| {
                string_min1(o, v, false)
            });
        });
    });
}

fn generate_step(o: &mut Out, value: &Y) {
    strict(
        o,
        Some(value),
        false,
        &["type", "role", "prompt", "limits", "approval", "retries"],
        |o, m| {
            o.key("type", |o| literal(o, get(m, "type"), "generate", false));
            o.key("role", |o| literal(o, get(m, "role"), "orchestrator", true));
            o.key("prompt", |o| string_min1(o, get(m, "prompt"), false));
            o.key("limits", |o| {
                strict(
                    o,
                    get(m, "limits"),
                    false,
                    &[
                        "step_types",
                        "max_steps",
                        "max_depth",
                        "kinds",
                        "require_after",
                        "require_last",
                    ],
                    |o, l| {
                        o.key("step_types", |o| {
                            array(o, get(l, "step_types"), false, true, |o, v| {
                                enum_(o, v, &["agent", "fanout", "human"], false)
                            });
                        });
                        o.key("max_steps", |o| int_min(o, get(l, "max_steps"), 1.0, false));
                        o.key("max_depth", |o| int_min(o, get(l, "max_depth"), 1.0, true));
                        o.key("kinds", |o| {
                            array(o, get(l, "kinds"), true, false, |o, v| {
                                string_min1(o, v, false)
                            });
                        });
                        o.key("require_after", |o| {
                            record(o, get(l, "require_after"), true, |o, v| {
                                literal(o, v, "reviewer", false)
                            });
                        });
                        o.key("require_last", |o| {
                            strict(o, get(l, "require_last"), true, &["kind"], |o, r| {
                                o.key("kind", |o| string_min1(o, get(r, "kind"), false));
                            });
                        });
                    },
                );
            });
            o.key("approval", |o| {
                enum_(o, get(m, "approval"), &["must", "auto"], true)
            });
            o.key("retries", |o| int_min(o, get(m, "retries"), 0.0, true));
        },
    );
}

fn end_step(o: &mut Out, value: &Y) {
    strict(o, Some(value), false, &["type"], |o, m| {
        o.key("type", |o| literal(o, get(m, "type"), "end", false));
    });
}

/// `workflowDefSchema` at the top level.
fn top(o: &mut Out, data: &Map<String, Y>) {
    strict(
        o,
        Some(&Y::Object(data.clone())),
        false,
        &[
            "id", "version", "title", "inputs", "policy", "steps", "edges", "entry",
        ],
        |o, m| {
            o.key("id", |o| string_min1(o, get(m, "id"), false));
            o.key("version", |o| int_min(o, get(m, "version"), 1.0, false));
            o.key("title", |o| string_min1(o, get(m, "title"), true));
            o.key("inputs", |o| {
                record(o, get(m, "inputs"), true, |o, v| {
                    literal(o, v, "string", false)
                });
            });
            o.key("policy", |o| policy(o, get(m, "policy")));
            o.key("steps", |o| record(o, get(m, "steps"), false, |_, _| {}));
            o.key("edges", |o| {
                array(o, get(m, "edges"), false, false, |_, _| {})
            });
            o.key("entry", |o| string_min1(o, get(m, "entry"), true));
        },
    );
}

fn policy(o: &mut Out, value: Option<&Y>) {
    strict(o, value, true, &["budget", "replan"], |o, m| {
        o.key("budget", |o| {
            strict(
                o,
                get(m, "budget"),
                true,
                &["orchestrator_turns", "message_turns"],
                |o, b| {
                    o.key("orchestrator_turns", |o| {
                        int_min(o, get(b, "orchestrator_turns"), 1.0, true)
                    });
                    o.key("message_turns", |o| {
                        int_min(o, get(b, "message_turns"), 1.0, true)
                    });
                },
            );
        });
        o.key("replan", |o| {
            let replan = get(m, "replan");
            if replan.is_none() {
                return;
            }
            union(
                o,
                &[&|o| literal(o, replan, "ask", false), &|o| {
                    strict(o, replan, false, &["auto", "then"], |o, r| {
                        o.key("auto", |o| int_min(o, get(r, "auto"), 0.0, false));
                        o.key("then", |o| literal(o, get(r, "then"), "ask", false));
                    });
                }],
            );
        });
    });
}

/// `edgeDefSchema`.
fn edge(o: &mut Out, value: &Y) {
    strict(
        o,
        Some(value),
        false,
        &["from", "to", "when", "maxLoops"],
        |o, m| {
            o.key("from", |o| string_min1(o, get(m, "from"), false));
            o.key("to", |o| string_min1(o, get(m, "to"), false));
            o.key("when", |o| string_min1(o, get(m, "when"), true));
            o.key("maxLoops", |o| int_min(o, get(m, "maxLoops"), 1.0, true));
        },
    );
}

fn path_to_string(path: &[Seg]) -> String {
    let mut acc = String::new();
    for seg in path {
        match seg {
            Seg::Index(i) => acc.push_str(&format!("[{i}]")),
            Seg::Key(k) => {
                if acc.is_empty() {
                    acc = k.clone();
                } else {
                    acc.push('.');
                    acc.push_str(k);
                }
            }
        }
    }
    acc
}

fn join_path(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_owned()
    } else if seg.is_empty() {
        prefix.to_owned()
    } else if seg.starts_with('[') {
        format!("{prefix}{seg}")
    } else {
        format!("{prefix}.{seg}")
    }
}

/// `issuesToErrors`.
fn to_errors(prefix: &str, issues: Vec<Issue>) -> Vec<WorkflowError> {
    let mut errors = Vec::new();
    for issue in issues {
        let path = join_path(prefix, &path_to_string(&issue.path));
        match issue.keys {
            Some(keys) => {
                for key in keys {
                    errors.push(WorkflowError::new(
                        join_path(&path, &key),
                        format!("unknown field '{key}'"),
                    ));
                }
            }
            None => errors.push(WorkflowError::new(path, issue.message)),
        }
    }
    errors
}

/// `stepErrors`: one step's schema check, so a bad `type` names the allowed values.
pub(crate) fn step_errors(id: &str, value: &Y) -> Vec<WorkflowError> {
    let prefix = format!("steps.{id}");
    let Some(map) = value.as_object() else {
        return vec![WorkflowError::new(
            prefix,
            "step must be a mapping with a type",
        )];
    };
    let step_type = match map.get("type") {
        Some(Y::String(t)) if STEP_TYPES.contains(&t.as_str()) => t.as_str(),
        _ => {
            return vec![WorkflowError::new(
                format!("{prefix}.type"),
                format!("step types allowed are {}", STEP_TYPES.join(", ")),
            )];
        }
    };
    let mut o = Out::default();
    match step_type {
        "agent" => agent_step(&mut o, value),
        "human" => human_step(&mut o, value),
        "fanout" => fanout_step(&mut o, value),
        "choose_workflow" => choose_step(&mut o, value),
        "generate" => generate_step(&mut o, value),
        _ => end_step(&mut o, value),
    }
    to_errors(&prefix, o.issues)
}

/// The shape errors of a whole workflow (`checkWorkflowShape`) and whether the top level
/// parsed (a definition is only built when both hold).
pub(crate) fn shape_errors(data: &Y) -> (Vec<WorkflowError>, bool) {
    let Some(map) = data.as_object() else {
        return (
            vec![WorkflowError::new("", "workflow must be a mapping")],
            false,
        );
    };
    let mut o = Out::default();
    top(&mut o, map);
    let top_ok = o.issues.is_empty();
    let mut errors = to_errors("", o.issues);
    if let Some(Y::Object(steps)) = map.get("steps") {
        for (id, value) in steps {
            errors.extend(step_errors(id, value));
        }
    }
    if let Some(Y::Array(edges)) = map.get("edges") {
        for (i, value) in edges.iter().enumerate() {
            let prefix = format!("edges[{i}]");
            if value.as_object().is_none() {
                errors.push(WorkflowError::new(prefix, "edge must be a mapping"));
                continue;
            }
            let mut o = Out::default();
            edge(&mut o, value);
            errors.extend(to_errors(&prefix, o.issues));
        }
    }
    let ok = top_ok && errors.is_empty();
    (errors, ok)
}
