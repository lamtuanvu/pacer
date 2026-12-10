//! Task classification (R15, FIX5): the rules classifier, the `Classifier` seam and `decide`.
//!
//! One function, [`classify_task_kind`], serves `route`, previews and the drain, so `route` shows
//! the drain's order (FIX5). Adapters for real model endpoints plug in through [`Classifier`]
//! (S2.3); until then every decision runs on [`Rules`]. `decide` falls back to the rules below
//! the decision's confidence floor or on an adapter error, logs a redacted entry to
//! `decisions.jsonl`, and hands each adapter the configured timeout.
use pacer_foundation::Ctx;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::Write, sync::OnceLock, time::Duration};

/// The task kinds a classifier may answer.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    TaskKind,
    Difficulty,
    Guard,
    ResultCheck,
}

impl Decision {
    pub fn name(self) -> &'static str {
        match self {
            Self::TaskKind => "task_kind",
            Self::Difficulty => "difficulty",
            Self::Guard => "guard",
            Self::ResultCheck => "result_check",
        }
    }

    /// `QUESTIONS[decision]` as it is logged.
    pub fn question(self) -> Value {
        match self {
            Self::TaskKind => json!({"type": "choice", "id": "task_kind",
                "instructions": "Which kind of task is this?",
                "criteria": {
                    "boilerplate": "Routine scaffolding or repetitive code",
                    "tests": "Writing or updating tests",
                    "docs": "Writing or updating documentation",
                    "rename": "Renaming symbols or files",
                    "migration": "Migrating data, APIs or dependencies",
                    "feature": "Adding or extending functionality",
                    "debug": "Investigating and fixing a bug",
                    "refactor": "Restructuring code while preserving behavior",
                    "performance": "Improving speed or resource usage",
                    "unfamiliar-code": "Working in unfamiliar code requiring substantial exploration",
                    "research": "Read-only investigation or research",
                    "default": "None of the above, or unclear"}}),
            Self::Difficulty => json!({"type": "score", "id": "difficulty",
                "instructions": "Can a mid-tier coding model complete this reliably? 1 = certainly",
                "min": 0, "max": 1}),
            Self::Guard => json!({"type": "yesno", "id": "guard",
                "instructions": "Is this execution work (writing/changing code, running builds) rather than design, review or read-only research?"}),
            Self::ResultCheck => json!({"type": "yesno", "id": "result_check",
                "instructions": "Does this result satisfy the brief?"}),
        }
    }
}

/// An adapter's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub value: Value,
    pub confidence: f64,
    pub probabilities: Option<Value>,
    pub latency_ms: f64,
    pub cost_usd: f64,
}

impl Answer {
    fn rules(value: Value, confidence: f64, probabilities: Option<Value>) -> Self {
        Self {
            value,
            confidence,
            probabilities,
            latency_ms: 0.0,
            cost_usd: 0.0,
        }
    }

    /// The logged shape, in TypeScript key order.
    pub fn to_json(&self) -> Value {
        let mut out = json!({"value": self.value, "confidence": self.confidence,
            "latencyMs": self.latency_ms, "costUsd": self.cost_usd});
        if let Some(p) = &self.probabilities {
            out["probabilities"] = p.clone();
        }
        out
    }
}

/// A source of classification answers. `state` is the JSON the question is asked over.
pub trait Classifier: Send + Sync {
    fn id(&self) -> &str;
    /// Whether the answer leaves the machine (shadow runs skip external adapters unless allowed).
    fn external(&self) -> bool;
    /// Answers within `timeout`; an error or an overrun falls back to the rules.
    fn ask(&self, state: &Value, decision: Decision, timeout: Duration) -> Result<Answer, String>;
}

/// A pattern with JavaScript's ASCII word boundaries and case folding (a regular expression
/// without the `u` flag): `(?-u:\b)` and `(?i-u:...)` keep non-ASCII letters out of both.
fn word(body: &str) -> Regex {
    never_failing(&format!("(?-u:\\b)(?i-u:{body})(?-u:\\b)"))
}

fn never_failing(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| {
        // Every pattern here is a literal covered by the tests; a never-matching class keeps
        // this total.
        Regex::new("[^\\s\\S]").unwrap_or_else(|e| panic!("{e}"))
    })
}

fn keywords() -> &'static [(&'static str, Regex)] {
    static KEYWORDS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    KEYWORDS.get_or_init(|| {
        [
            ("tests", "tests?|testing"),
            ("docs", "docs?|documentation"),
            ("rename", "rename|renaming"),
            ("migration", "migrate|migration|migrating"),
            ("debug", "debug|debugging|bug|bugs|fix"),
            ("refactor", "refactor|refactoring"),
            (
                "performance",
                "performance|optimize|optimization|optimizing",
            ),
            ("boilerplate", "boilerplate|scaffold|scaffolding"),
            ("research", "research|investigate|investigation"),
        ]
        .into_iter()
        .map(|(kind, body)| (kind, word(body)))
        .collect()
    })
}

fn feature_verb() -> &'static Regex {
    static VERB: OnceLock<Regex> = OnceLock::new();
    VERB.get_or_init(|| word("add|implement|build|create|support"))
}

fn base_score(kind: &str) -> Option<f64> {
    Some(match kind {
        "boilerplate" | "docs" | "rename" => 0.9,
        "tests" => 0.8,
        "migration" | "feature" => 0.7,
        "refactor" => 0.6,
        "debug" | "research" => 0.5,
        "performance" => 0.45,
        "unfamiliar-code" => 0.4,
        _ => return None,
    })
}

/// `briefText`: goal, scope, context and constraints joined by newlines.
fn brief_text(state: &Value) -> String {
    ["goal", "scope", "context", "constraints"]
        .iter()
        .filter_map(|key| state[*key].as_str().filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// JavaScript `string.length`: UTF-16 code units.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The rules classifier (`plugins/pacer-classify/rules.ts`).
pub struct Rules;

impl Rules {
    fn task_kind(state: &Value) -> Answer {
        if let Some(kind) = state["planner_kind"].as_str().filter(|k| KINDS.contains(k)) {
            return Answer::rules(json!(kind), 1.0, None);
        }
        let text = brief_text(state);
        let matches: Vec<&str> = keywords()
            .iter()
            .filter(|(_, pattern)| pattern.is_match(&text))
            .map(|(kind, _)| *kind)
            .collect();
        if let [kind] = matches.as_slice() {
            return Answer::rules(json!(kind), 0.7, None);
        }
        if matches.is_empty() && feature_verb().is_match(&text) {
            return Answer::rules(json!("feature"), 0.6, None);
        }
        Answer::rules(json!("default"), 0.5, None)
    }

    fn difficulty(state: &Value) -> Answer {
        let mut score = state["kind"].as_str().and_then(base_score).unwrap_or(0.7);
        if js_len(&brief_text(state)) > 2000 {
            score -= 0.1;
        }
        let scope_items = state["scope"].as_str().map_or(0, |scope| {
            scope
                .split([',', '\n'])
                .filter(|item| !item.trim().is_empty())
                .count()
        });
        if scope_items > 5 {
            score -= 0.1;
        }
        if state["repo_files"].as_f64().is_some_and(|n| n > 5000.0) {
            score -= 0.1;
        }
        let score = (score.clamp(0.0, 1.0) * 100.0).round() / 100.0;
        Answer::rules(json!(score), 0.6, None)
    }

    fn guard(state: &Value) -> Answer {
        const ALLOWED: [&str; 4] = ["Explore", "Plan", "claude-code-guide", "statusline-setup"];
        let kind = state["subagent_type"].as_str().unwrap_or("");
        let lower = kind.to_ascii_lowercase();
        let read_only = ALLOWED.contains(&kind)
            || lower.contains("reviewer")
            || lower.contains("analyzer")
            || kind.starts_with("pr-review-toolkit:")
            || kind.starts_with("pacer-")
            || kind.starts_with("pacer:")
            || kind.ends_with("-executor");
        let execution = !read_only;
        let p = if execution {
            json!({"yes": 0.9, "no": 0.1})
        } else {
            json!({"yes": 0.1, "no": 0.9})
        };
        Answer::rules(json!(execution), 0.9, Some(p))
    }

    fn result_check(state: &Value) -> Answer {
        if let Some(passed) = state["acceptance"]["passed"].as_bool() {
            let tail = state["acceptance"]["tail"].as_str().unwrap_or("").trim();
            return Answer::rules(
                json!(passed),
                if tail.is_empty() { 0.6 } else { 0.95 },
                None,
            );
        }
        Answer::rules(json!(state["status"] == "done"), 0.5, None)
    }
}

impl Classifier for Rules {
    fn id(&self) -> &str {
        "rules"
    }
    fn external(&self) -> bool {
        false
    }
    fn ask(&self, state: &Value, decision: Decision, _: Duration) -> Result<Answer, String> {
        Ok(match decision {
            Decision::TaskKind => Self::task_kind(state),
            Decision::Difficulty => Self::difficulty(state),
            Decision::Guard => Self::guard(state),
            Decision::ResultCheck => Self::result_check(state),
        })
    }
}

/// The adapters a decision may use: the rules, plus any registered by S2.3.
pub struct Adapters {
    others: HashMap<String, Box<dyn Classifier>>,
}

impl Default for Adapters {
    fn default() -> Self {
        Self::new()
    }
}

impl Adapters {
    /// The rules only: the no-op default.
    pub fn new() -> Self {
        Self {
            others: HashMap::new(),
        }
    }

    pub fn register(&mut self, adapter: Box<dyn Classifier>) {
        self.others.insert(adapter.id().to_owned(), adapter);
    }

    fn get(&self, id: &str) -> Option<&dyn Classifier> {
        match id {
            "rules" => Some(&Rules),
            other => self.others.get(other).map(Box::as_ref),
        }
    }
}

/// The part of the strategy's `classifier:` section a decision reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub configured: bool,
    default: String,
    decisions: HashMap<&'static str, (String, f64)>,
    pub verify_kind: bool,
    pub max_for_cheap: f64,
    shadow: Vec<String>,
    shadow_external: bool,
    pub timeout: Duration,
    log_state: String,
}

impl Config {
    /// From a loaded strategy. A bad section was refused at load, so this reads leniently.
    pub fn from_strategy(strategy: &Value) -> Self {
        let section = &strategy["classifier"];
        let configured = section.as_object().is_some_and(|o| !o.is_empty());
        let default = section["default"].as_str().unwrap_or("rules").to_owned();
        let mut decisions = HashMap::new();
        for decision in [
            Decision::TaskKind,
            Decision::Difficulty,
            Decision::Guard,
            Decision::ResultCheck,
        ] {
            let d = &section["decisions"][decision.name()];
            decisions.insert(
                decision.name(),
                (
                    d["use"].as_str().unwrap_or(&default).to_owned(),
                    d["min_confidence"].as_f64().unwrap_or(0.6),
                ),
            );
        }
        let difficulty = &section["decisions"]["difficulty"];
        Self {
            configured,
            default,
            decisions,
            verify_kind: section["decisions"]["task_kind"]["verify_kind"] == true,
            max_for_cheap: difficulty["max_for_cheap"]
                .as_f64()
                .unwrap_or(if difficulty.is_object() { 0.6 } else { 0.0 }),
            shadow: section["shadow"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            shadow_external: section["shadow_external"] == true,
            timeout: Duration::from_millis(
                section["timeout_ms"]
                    .as_f64()
                    .filter(|t| *t > 0.0)
                    .unwrap_or(3000.0) as u64,
            ),
            log_state: section["log_state"].as_str().map_or_else(
                || (if configured { "full" } else { "trimmed" }).to_owned(),
                str::to_owned,
            ),
        }
    }

    fn uses(&self, decision: Decision) -> &str {
        self.decisions
            .get(decision.name())
            .map_or(self.default.as_str(), |d| d.0.as_str())
    }

    fn min_confidence(&self, decision: Decision) -> f64 {
        self.decisions.get(decision.name()).map_or(0.6, |d| d.1)
    }
}

/// What `decide` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct Decided {
    pub answer: Answer,
    pub adapter: String,
    pub fallback: bool,
}

/// A decision's inputs.
pub struct Ask<'a> {
    pub decision: Decision,
    pub state: &'a Value,
    pub acted_on: bool,
    pub task_id: Option<&'a str>,
    /// Overrides the configured adapter (`rules` for a tagged kind).
    pub use_adapter: Option<&'a str>,
}

/// Redacts bearer tokens, keys and long opaque strings from an error and caps it at 200
/// characters, as the TypeScript `errorMessage` does.
pub fn redact_error(message: &str) -> String {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        vec![
            (
                never_failing(r#"(?i-u:\bBearer)\s+[^\s,;"']+"#),
                "Bearer [redacted]",
            ),
            (never_failing(r"(?-u:\b)sk-[A-Za-z0-9_-]+"), "[redacted]"),
            (never_failing(r"[A-Za-z0-9+/_=-]{32,}"), "[redacted]"),
        ]
    });
    let mut text = message.to_owned();
    for (pattern, with) in patterns {
        text = pattern.replace_all(&text, *with).into_owned();
    }
    let units: Vec<u16> = text.encode_utf16().take(200).collect();
    String::from_utf16_lossy(&units)
}

/// `stateHash`: the first 16 hex digits of the state's SHA-256.
pub fn state_hash(state: &Value) -> String {
    let text = serde_json::to_string(state).unwrap_or_default();
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// `redactState`: the home directory becomes `~`, and strings are cut at 200 characters.
pub fn redact_state(state: &Value, home: &str) -> Value {
    match state {
        Value::String(text) => {
            let mut out = text.clone();
            if !home.is_empty() {
                let mut result = String::new();
                let mut rest = text.as_str();
                while let Some(at) = rest.find(home) {
                    let end = at + home.len();
                    let boundary = end == rest.len() || rest[end..].starts_with('/');
                    result.push_str(&rest[..at]);
                    result.push_str(if boundary { "~" } else { home });
                    rest = &rest[end..];
                }
                result.push_str(rest);
                out = result;
            }
            if js_len(&out) > 200 {
                let units: Vec<u16> = out.encode_utf16().take(200).collect();
                out = format!("{}...", String::from_utf16_lossy(&units));
            }
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| redact_state(v, home)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_state(v, home)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn decision_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("d-{hex}")
}

/// Appends one entry to `decisions.jsonl`, rotating past 10 MiB. A logging failure never
/// fails a decision.
fn append_decision(ctx: &Ctx, entry: &Value) {
    let path = ctx.pacer_home.join("decisions.jsonl");
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(&ctx.pacer_home)?;
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 10 * 1024 * 1024) {
            let mut rotated = path.clone().into_os_string();
            rotated.push(".1");
            std::fs::rename(&path, rotated)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        writeln!(file, "{}", serde_json::to_string(entry).unwrap_or_default())
    };
    let _ = write();
}

/// `decide`: asks the configured adapter, falls back to the rules below the confidence floor or
/// on error, logs the outcome, and returns it. A rules error is the caller's.
pub fn decide(
    ctx: &Ctx,
    config: &Config,
    adapters: &Adapters,
    ask: &Ask<'_>,
) -> Result<Decided, String> {
    let decision = ask.decision;
    let use_id = ask.use_adapter.unwrap_or_else(|| config.uses(decision));
    let home = ctx.home.to_string_lossy();
    let logged_state = match config.log_state.as_str() {
        "none" => Value::Null,
        "trimmed" => redact_state(ask.state, &home),
        _ => ask.state.clone(),
    };
    let log = |extra: Vec<(&str, Value)>| {
        let mut entry = json!({"ts": ctx.now, "decision": decision.name(),
            "state_hash": state_hash(ask.state), "question": decision.question()});
        if let Some(id) = ask.task_id {
            entry["task_id"] = json!(id);
        }
        entry["id"] = json!(decision_id());
        entry["state"] = logged_state.clone();
        for (key, value) in extra {
            entry[key] = value;
        }
        append_decision(ctx, &entry);
    };
    let timeout = config.timeout;
    let ask_one = |id: &str| -> Result<(String, Answer), String> {
        let adapter = adapters
            .get(id)
            .ok_or_else(|| format!("adapter {id} is not available in this build"))?;
        adapter
            .ask(ask.state, decision, timeout)
            .map(|answer| (adapter.id().to_owned(), answer))
    };
    let mut shadows: Vec<&str> = Vec::new();
    for id in &config.shadow {
        if id != use_id && !shadows.contains(&id.as_str()) {
            shadows.push(id);
        }
    }
    let run_shadows = || {
        for id in &shadows {
            let Some(adapter) = adapters.get(id) else {
                continue;
            };
            if adapter.external() && !config.shadow_external {
                continue;
            }
            match ask_one(id) {
                Ok((name, answer)) => log(vec![
                    ("adapter", json!(name)),
                    ("answer", answer.to_json()),
                    ("acted_on", json!(false)),
                    ("fallback", json!(false)),
                    ("shadow", json!(true)),
                ]),
                Err(error) => log(vec![
                    ("adapter", json!(id)),
                    ("answer", Value::Null),
                    ("acted_on", json!(false)),
                    ("fallback", json!(false)),
                    ("shadow", json!(true)),
                    ("error", json!(redact_error(&error))),
                ]),
            }
        }
    };
    let mut attempted = None;
    let mut reason = None;
    let mut result = None;
    match ask_one(use_id) {
        Ok((name, answer)) => {
            if use_id != "rules" && answer.confidence < config.min_confidence(decision) {
                reason = Some(format!(
                    "confidence {} below {}",
                    answer.confidence,
                    config.min_confidence(decision)
                ));
                attempted = Some(answer);
            } else {
                result = Some((name, answer));
            }
        }
        Err(error) => {
            if use_id == "rules" {
                if decision != Decision::Guard {
                    run_shadows();
                }
                return Err(error);
            }
            reason = Some(redact_error(&error));
        }
    }
    let fallback = reason.is_some();
    let (adapter, answer) = match result {
        Some(done) => done,
        None => ask_one("rules")?,
    };
    let mut extra = vec![
        ("adapter", json!(adapter)),
        ("answer", answer.to_json()),
        ("acted_on", json!(ask.acted_on)),
        ("fallback", json!(fallback)),
    ];
    if let Some(reason) = reason {
        extra.push(("fallback_from", json!(use_id)));
        extra.push(("fallback_reason", json!(reason)));
    }
    if let Some(attempted) = attempted {
        extra.push(("attempted", attempted.to_json()));
    }
    log(extra);
    if decision != Decision::Guard {
        run_shadows();
    }
    Ok(Decided {
        answer,
        adapter,
        fallback,
    })
}

/// The task-kind state asked over (`taskKindState`).
pub fn task_kind_state(
    goal: &str,
    scope: Option<&str>,
    context: Option<&str>,
    constraints: Option<&str>,
    planner_kind: Option<&str>,
) -> Value {
    let mut state = serde_json::Map::new();
    state.insert("goal".into(), json!(goal));
    if let Some(scope) = scope {
        state.insert("scope".into(), json!(scope));
    }
    if let Some(context) = context {
        let units: Vec<u16> = context.encode_utf16().take(4000).collect();
        state.insert("context".into(), json!(String::from_utf16_lossy(&units)));
    }
    if let Some(constraints) = constraints {
        state.insert("constraints".into(), json!(constraints));
    }
    state.insert("planner_kind".into(), json!(planner_kind));
    Value::Object(state)
}

/// Where a stored kind came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindSource {
    /// The planner tagged the task.
    Planner,
    /// A classifier chose it.
    Classifier,
}

impl KindSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Classifier => "classifier",
        }
    }
}

/// FIX5: the one classification step. A tagged kind wins (the rules answer it at confidence 1);
/// a kind-less task is classified once, by the configured adapter, and the caller stores
/// the kind with its source. `None` when no kind fits (`default`).
pub fn classify_task_kind(
    ctx: &Ctx,
    config: &Config,
    adapters: &Adapters,
    state: &Value,
    task_id: Option<&str>,
    acted_on: bool,
) -> Option<(String, KindSource)> {
    let tagged = state["planner_kind"].as_str().filter(|k| KINDS.contains(k));
    let decided = decide(
        ctx,
        config,
        adapters,
        &Ask {
            decision: Decision::TaskKind,
            state,
            acted_on,
            task_id,
            use_adapter: tagged.is_some().then_some("rules"),
        },
    )
    .ok()?;
    let value = decided
        .answer
        .value
        .as_str()
        .filter(|v| KINDS.contains(v))?;
    Some((
        value.to_owned(),
        if tagged.is_some() {
            KindSource::Planner
        } else {
            KindSource::Classifier
        },
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::collections::HashMap as Map;

    fn rules(state: Value, decision: Decision) -> Answer {
        Rules
            .ask(&state, decision, Duration::from_secs(3))
            .expect("rules answer")
    }

    #[test]
    fn a_planner_tag_gives_confidence_one() {
        let a = rules(
            json!({"goal": "fix tests", "planner_kind": "docs"}),
            Decision::TaskKind,
        );
        assert_eq!((a.value, a.confidence), (json!("docs"), 1.0));
        let a = rules(
            json!({"goal": "fix it", "planner_kind": "nonsense"}),
            Decision::TaskKind,
        );
        assert_eq!(a.value, json!("debug"));
    }

    #[test]
    fn exactly_one_keyword_group_gives_point_seven() {
        for (goal, kind) in [
            ("write tests for the parser", "tests"),
            ("update the Documentation", "docs"),
            ("rename the module", "rename"),
            ("migrate to v2", "migration"),
            ("fix the flaky thing", "debug"),
            ("refactor the loop", "refactor"),
            ("optimize startup", "performance"),
            ("scaffold a service", "boilerplate"),
            ("investigate the leak", "research"),
        ] {
            let a = rules(json!({"goal": goal}), Decision::TaskKind);
            assert_eq!((a.value, a.confidence), (json!(kind), 0.7), "{goal}");
        }
    }

    #[test]
    fn several_groups_or_none_fall_to_default_and_a_verb_gives_feature() {
        let both = rules(json!({"goal": "fix the tests"}), Decision::TaskKind);
        assert_eq!((both.value, both.confidence), (json!("default"), 0.5));
        let feature = rules(json!({"goal": "add a settings page"}), Decision::TaskKind);
        assert_eq!((feature.value, feature.confidence), (json!("feature"), 0.6));
        let none = rules(json!({"goal": "ponder"}), Decision::TaskKind);
        assert_eq!(none.value, json!("default"));
        // JavaScript word boundaries are ASCII: an accented neighbour still bounds the word.
        let accent = rules(json!({"goal": "testé"}), Decision::TaskKind);
        assert_eq!(accent.value, json!("tests"));
        let word = rules(json!({"goal": "contests"}), Decision::TaskKind);
        assert_eq!(word.value, json!("default"));
    }

    #[test]
    fn scope_context_and_constraints_count_as_the_brief() {
        let a = rules(
            json!({"goal": "do it", "scope": "docs"}),
            Decision::TaskKind,
        );
        assert_eq!(a.value, json!("docs"));
        let a = rules(
            json!({"goal": "do it", "context": "bug"}),
            Decision::TaskKind,
        );
        assert_eq!(a.value, json!("debug"));
    }

    #[test]
    fn difficulty_starts_at_the_kind_and_loses_a_tenth_per_penalty() {
        let base = rules(json!({"goal": "g", "kind": "docs"}), Decision::Difficulty);
        assert_eq!((base.value, base.confidence), (json!(0.9), 0.6));
        let long = "x".repeat(2001);
        let a = rules(json!({"goal": long, "kind": "docs"}), Decision::Difficulty);
        assert_eq!(a.value, json!(0.8));
        let scope = "a,b,c,d,e,f";
        let a = rules(
            json!({"goal": "g", "scope": scope, "repo_files": 6000, "kind": "debug"}),
            Decision::Difficulty,
        );
        assert_eq!(a.value, json!(0.3));
        let a = rules(json!({"goal": "g"}), Decision::Difficulty);
        assert_eq!(a.value, json!(0.7));
    }

    #[test]
    fn guard_and_result_check_follow_the_plugin() {
        let g = |t: &str| rules(json!({"subagent_type": t}), Decision::Guard).value;
        assert_eq!(g("Explore"), json!(false));
        assert_eq!(g("code-reviewer"), json!(false));
        assert_eq!(g("pacer-helper"), json!(false));
        assert_eq!(g("foo-executor"), json!(false));
        assert_eq!(g("general-purpose"), json!(true));
        let r = rules(
            json!({"acceptance": {"passed": true, "tail": "ok"}}),
            Decision::ResultCheck,
        );
        assert_eq!((r.value, r.confidence), (json!(true), 0.95));
        let r = rules(
            json!({"acceptance": {"passed": false, "tail": " "}}),
            Decision::ResultCheck,
        );
        assert_eq!(r.confidence, 0.6);
        let r = rules(json!({"status": "done"}), Decision::ResultCheck);
        assert_eq!((r.value, r.confidence), (json!(true), 0.5));
    }

    struct Fixed(&'static str, Result<f64, &'static str>);
    impl Classifier for Fixed {
        fn id(&self) -> &str {
            self.0
        }
        fn external(&self) -> bool {
            true
        }
        fn ask(&self, _: &Value, _: Decision, _: Duration) -> Result<Answer, String> {
            self.1
                .map(|confidence| Answer {
                    value: json!("tests"),
                    confidence,
                    probabilities: None,
                    latency_ms: 4.0,
                    cost_usd: 0.0,
                })
                .map_err(str::to_owned)
        }
    }

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx::with(dir.into(), dir.join(".pacer"), Map::new(), 10.0)
    }

    fn configured(extra: Value) -> Config {
        let mut section = json!({"default": "ollama"});
        for (k, v) in extra.as_object().into_iter().flatten() {
            section[k] = v.clone();
        }
        Config::from_strategy(&json!({"classifier": section}))
    }

    #[test]
    fn a_low_confidence_or_failing_adapter_falls_back_to_the_rules_and_is_logged() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ctx(dir.path());
        let state = json!({"goal": "write tests", "planner_kind": null});
        let ask = |use_adapter| Ask {
            decision: Decision::TaskKind,
            state: &state,
            acted_on: false,
            task_id: None,
            use_adapter,
        };
        let mut adapters = Adapters::new();
        adapters.register(Box::new(Fixed("ollama", Ok(0.3))));
        let done = decide(&ctx, &configured(json!({})), &adapters, &ask(None)).expect("decided");
        assert!(done.fallback);
        assert_eq!(done.adapter, "rules");
        let mut adapters = Adapters::new();
        adapters.register(Box::new(Fixed("ollama", Err("boom Bearer abc123"))));
        let done = decide(&ctx, &configured(json!({})), &adapters, &ask(None)).expect("decided");
        assert!(done.fallback);
        let missing =
            decide(&ctx, &configured(json!({})), &Adapters::new(), &ask(None)).expect("decided");
        assert_eq!(missing.adapter, "rules");
        let confident = decide(
            &ctx,
            &configured(json!({})),
            &{
                let mut a = Adapters::new();
                a.register(Box::new(Fixed("ollama", Ok(0.9))));
                a
            },
            &ask(None),
        )
        .expect("decided");
        assert_eq!(
            (confident.adapter.as_str(), confident.fallback),
            ("ollama", false)
        );
        let log = std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl")).expect("log");
        let lines: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["fallback_reason"], "confidence 0.3 below 0.6");
        assert_eq!(lines[0]["attempted"]["confidence"], 0.3);
        assert_eq!(lines[1]["fallback_reason"], "boom Bearer [redacted]");
        assert_eq!(lines[0]["state_hash"].as_str().map(str::len), Some(16));
        assert_eq!(lines[3]["adapter"], "ollama");
    }

    #[test]
    fn a_tagged_kind_is_answered_by_the_rules_and_a_default_is_no_kind() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ctx(dir.path());
        let cfg = Config::from_strategy(&json!({}));
        let none = Adapters::new();
        let tagged = task_kind_state("whatever", None, None, None, Some("refactor"));
        assert_eq!(
            classify_task_kind(&ctx, &cfg, &none, &tagged, None, true),
            Some(("refactor".into(), KindSource::Planner))
        );
        let goal = task_kind_state("fix the flaky parser", None, None, None, None);
        assert_eq!(
            classify_task_kind(&ctx, &cfg, &none, &goal, None, false),
            Some(("debug".into(), KindSource::Classifier))
        );
        let vague = task_kind_state("ponder", None, None, None, None);
        assert_eq!(
            classify_task_kind(&ctx, &cfg, &none, &vague, None, false),
            None
        );
    }

    #[test]
    fn logged_state_is_trimmed_by_default_and_full_when_configured() {
        let long = "y".repeat(300);
        let state = json!({"goal": format!("see /home/me/x {long}")});
        let trimmed = redact_state(&state, "/home/me");
        let text = trimmed["goal"].as_str().expect("text");
        assert!(text.starts_with("see ~/x "));
        assert!(text.ends_with("..."));
        assert_eq!(
            redact_state(&json!("/home/meat"), "/home/me"),
            json!("/home/meat")
        );
        assert_eq!(Config::from_strategy(&json!({})).log_state, "trimmed");
        assert_eq!(configured(json!({})).log_state, "full");
        assert_eq!(state_hash(&json!({"a": 1})).len(), 16);
    }
}
