//! Run and step rows as the TypeScript store maps them (`runFromRow`, `stepFromRow`,
//! `runEntityValue` in `src/workflow/store.ts`): the column set is the schema pin, the JSON
//! key order is the TypeScript object's insertion order.
use rusqlite::Row;
use serde_json::{Map, Value, json};

pub const RUN_TERMINAL: [&str; 3] = ["done", "failed", "stopped"];
/// Task states whose settlement a step instance follows (`partial` and `needs_input` stay out).
pub const SETTLE_STATES: [&str; 4] = ["done", "failed", "stopped", "limit"];

/// A stored number the way Bun's `JSON.parse` of a SQLite REAL returns it.
pub fn num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// `workflow_runs` row, every column the pin has.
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

fn nonempty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.is_empty())
}

impl RunRow {
    pub fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        let loops: Option<String> = r.get("loops")?;
        Ok(Self {
            id: r.get("id")?,
            workflow: r.get::<_, Option<String>>("workflow")?.unwrap_or_default(),
            version: r.get::<_, Option<i64>>("version")?.unwrap_or_default(),
            repo: r.get::<_, Option<String>>("repo")?.unwrap_or_default(),
            brief: r.get::<_, Option<String>>("brief")?.unwrap_or_default(),
            title: r.get::<_, Option<String>>("title")?.unwrap_or_default(),
            status: r.get::<_, Option<String>>("status")?.unwrap_or_default(),
            reason: r.get("reason")?,
            loops: loops
                .and_then(|t| serde_json::from_str::<Map<String, Value>>(&t).ok())
                .unwrap_or_default(),
            rev: r.get::<_, Option<i64>>("rev")?.unwrap_or_default(),
            created_at: r.get::<_, Option<f64>>("created_at")?.unwrap_or_default(),
            updated_at: r.get::<_, Option<f64>>("updated_at")?.unwrap_or_default(),
            auto: r.get("auto")?,
            planner: nonempty(r.get("planner")?),
            orchestrator_task_id: nonempty(r.get("orchestrator_task_id")?),
            session_id: nonempty(r.get("session_id")?),
            budget: nonempty(r.get("budget")?),
            spent: nonempty(r.get("spent")?),
            next_wake_at: r.get("next_wake_at")?,
            orchestrator_state: nonempty(r.get("orchestrator_state")?),
            parent_run_id: nonempty(r.get("parent_run_id")?),
            parent_step: nonempty(r.get("parent_step")?),
            strict_steps: nonempty(r.get("strict_steps")?),
            pending_planner: nonempty(r.get("pending_planner")?),
            step_mode: r.get("step_mode")?,
            root_task_id: nonempty(r.get("root_task_id")?),
            branch: nonempty(r.get("branch")?),
            base_ref: nonempty(r.get("base_ref")?),
            base_sha: nonempty(r.get("base_sha")?),
            publish_opt_in: r.get("publish_opt_in")?,
            pr_url: nonempty(r.get("pr_url")?),
            conflict: r.get("conflict")?,
            priority: r.get("priority")?,
            paused_reason: r.get("paused_reason")?,
            last_seen_at: r.get("last_seen_at")?,
            summary: nonempty(r.get("summary")?),
            summary_at: r.get("summary_at")?,
            meaningful_at: r.get("meaningful_at")?,
            letter: nonempty(r.get("letter")?),
            entry_seed: nonempty(r.get("entry_seed")?),
            origin: nonempty(r.get("origin")?),
            project_key: nonempty(r.get("project_key")?),
        })
    }

    pub fn is_terminal(&self) -> bool {
        RUN_TERMINAL.contains(&self.status.as_str())
    }

    /// `pausedReason` as `runFromRow` keeps it: only the four known values.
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

    /// `runFromRow`: the run as the store returns it (`run.list`, `run.start`).
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), json!(self.id));
        o.insert("workflow".into(), json!(self.workflow));
        o.insert("version".into(), json!(self.version));
        o.insert("repo".into(), json!(self.repo));
        o.insert("brief".into(), json!(self.brief));
        o.insert("title".into(), json!(self.title));
        o.insert("status".into(), json!(self.status));
        if let Some(r) = &self.reason {
            o.insert("reason".into(), json!(r));
        }
        o.insert("rev".into(), json!(self.rev));
        o.insert("createdAt".into(), num(self.created_at));
        o.insert("updatedAt".into(), num(self.updated_at));
        o.insert("loops".into(), Value::Object(self.loops.clone()));
        if let Some(a) = self.auto {
            o.insert("auto".into(), json!(a == 1));
        }
        let text = |o: &mut Map<String, Value>, k: &str, v: &Option<String>| {
            if let Some(v) = v {
                o.insert(k.into(), json!(v));
            }
        };
        text(&mut o, "planner", &self.planner);
        text(&mut o, "orchestratorTaskId", &self.orchestrator_task_id);
        text(&mut o, "sessionId", &self.session_id);
        text(&mut o, "budget", &self.budget);
        text(&mut o, "spent", &self.spent);
        if let Some(n) = self.next_wake_at {
            o.insert("nextWakeAt".into(), num(n));
        }
        text(&mut o, "orchestratorState", &self.orchestrator_state);
        text(&mut o, "parentRunId", &self.parent_run_id);
        text(&mut o, "parentStep", &self.parent_step);
        if let Some(steps) = self
            .strict_steps
            .as_deref()
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
        {
            o.insert("strictSteps".into(), steps);
        }
        text(&mut o, "pendingPlanner", &self.pending_planner);
        let mode = if self.step_mode.as_deref() == Some("work_node") {
            "work_node"
        } else {
            "plain"
        };
        o.insert("stepMode".into(), json!(mode));
        text(&mut o, "rootTaskId", &self.root_task_id);
        text(&mut o, "branch", &self.branch);
        text(&mut o, "baseRef", &self.base_ref);
        text(&mut o, "baseSha", &self.base_sha);
        if self.publish_opt_in.as_deref() == Some("draft") {
            o.insert("publishOptIn".into(), json!("draft"));
        }
        text(&mut o, "prUrl", &self.pr_url);
        if let Some(conflicts) = parse_conflicts(self.conflict.as_deref()) {
            o.insert("conflict".into(), conflicts);
        }
        o.insert("priority".into(), json!(self.priority()));
        if let Some(p) = self.paused() {
            o.insert("pausedReason".into(), json!(p));
        }
        if let Some(n) = self.last_seen_at {
            o.insert("lastSeenAt".into(), num(n));
        }
        text(&mut o, "summary", &self.summary);
        if let Some(n) = self.summary_at {
            o.insert("summaryAt".into(), num(n));
        }
        o.insert(
            "meaningfulAt".into(),
            num(self.meaningful_at.unwrap_or(self.updated_at)),
        );
        text(&mut o, "letter", &self.letter);
        text(&mut o, "origin", &self.origin);
        text(&mut o, "projectKey", &self.project_key);
        Value::Object(o)
    }

    /// `runEntityValue`: the stored run plus the `orchestrator` block (`run.get`, events).
    pub fn entity_value(&self) -> Value {
        let mut v = self.to_value();
        let mut orch = Map::new();
        orch.insert(
            "state".into(),
            json!(self.orchestrator_state.as_deref().unwrap_or("idle")),
        );
        if let Some(p) = self.pending_planner.as_ref().or(self.planner.as_ref()) {
            orch.insert("planner".into(), json!(p));
        }
        if let Some(r) = &self.reason {
            orch.insert("reason".into(), json!(r));
        }
        if let Some(n) = self.next_wake_at {
            orch.insert("next_wake_at".into(), num(n));
        }
        if let Some(s) = &self.session_id {
            orch.insert("session_id".into(), json!(s));
        }
        v["orchestrator"] = Value::Object(orch);
        v
    }
}

/// `parseRunConflicts`: a list of conflict entries; anything else is absent.
fn parse_conflicts(raw: Option<&str>) -> Option<Value> {
    let parsed: Value = serde_json::from_str(raw?).ok()?;
    let list = match parsed {
        Value::Array(items) => items,
        obj @ Value::Object(_) => vec![obj],
        _ => return None,
    };
    let kept: Vec<Value> = list
        .into_iter()
        .filter(|e| e.get("taskId").is_some_and(Value::is_string))
        .collect();
    (!kept.is_empty()).then_some(Value::Array(kept))
}

/// One step instance: `(run, step, attempt, branch)`; the branch is `""` for none.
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

impl StepRow {
    pub fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        let result: Option<String> = r.get("result")?;
        Ok(Self {
            key: StepKey {
                run_id: r.get("run_id")?,
                step_id: r.get("step_id")?,
                attempt: r.get("attempt")?,
                branch: r.get::<_, Option<String>>("branch")?.unwrap_or_default(),
            },
            task_id: r.get("task_id")?,
            status: r.get::<_, Option<String>>("status")?.unwrap_or_default(),
            result: result.and_then(|t| serde_json::from_str(&t).ok()),
            error: r.get("error")?,
            started_at: r.get::<_, Option<f64>>("started_at")?.unwrap_or_default(),
            ended_at: r.get("ended_at")?,
            advanced_at: r.get("advanced_at")?,
            trigger: r.get("trigger")?,
        })
    }

    pub fn branch(&self) -> Option<&str> {
        Some(self.key.branch.as_str()).filter(|b| !b.is_empty())
    }

    /// `stepFromRow`.
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("runId".into(), json!(self.key.run_id));
        o.insert("stepId".into(), json!(self.key.step_id));
        o.insert("attempt".into(), json!(self.key.attempt));
        if let Some(b) = self.branch() {
            o.insert("branch".into(), json!(b));
        }
        if let Some(t) = &self.task_id {
            o.insert("taskId".into(), json!(t));
        }
        o.insert("status".into(), json!(self.status));
        if let Some(r) = &self.result {
            o.insert("result".into(), r.clone());
        }
        if let Some(e) = &self.error {
            o.insert("error".into(), json!(e));
        }
        o.insert("startedAt".into(), num(self.started_at));
        if let Some(n) = self.ended_at {
            o.insert("endedAt".into(), num(n));
        }
        if let Some(n) = self.advanced_at {
            o.insert("advancedAt".into(), num(n));
        }
        if let Some(t) = &self.trigger {
            o.insert("trigger".into(), json!(t));
        }
        Value::Object(o)
    }
}

/// `fanoutAttempt`: the fan-out attempt a row belongs to: its own, or for a retried branch
/// (trigger `retry:<n>:...`) the attempt whose branch it replaces.
pub fn fanout_attempt(row: &StepRow) -> i64 {
    row.trigger
        .as_deref()
        .and_then(|t| t.strip_prefix("retry:"))
        .and_then(|rest| rest.split_once(':'))
        .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(n, _)| n.parse().ok())
        .unwrap_or(row.key.attempt)
}

/// `speaksFor`: whether `row`, rather than `prior`, carries its step's result: a later fan-out
/// attempt wins, then the join row over any branch, then the later attempt.
pub fn speaks_for(row: &StepRow, prior: &StepRow) -> bool {
    let (a, b) = (fanout_attempt(row), fanout_attempt(prior));
    if a != b {
        return a > b;
    }
    let (joined, prior_joined) = (row.key.branch.is_empty(), prior.key.branch.is_empty());
    if joined != prior_joined {
        return joined;
    }
    row.key.attempt >= prior.key.attempt
}

/// `stepRequestId`: the delegation request id of a step instance, stable per attempt.
pub fn step_request_id(key: &StepKey) -> String {
    format!(
        "wf:{}:{}:{}:{}",
        key.run_id, key.step_id, key.attempt, key.branch
    )
}

/// `stepWakeRef`: a wake-up reference that names the owning run.
pub fn step_wake_ref(key: &StepKey) -> String {
    if key.branch.is_empty() {
        format!("{}/{}#{}", key.run_id, key.step_id, key.attempt)
    } else {
        format!(
            "{}/{}#{}/{}",
            key.run_id, key.step_id, key.attempt, key.branch
        )
    }
}

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// `<prefix>` plus 10 lowercase base32 characters (`newRunId`, `newQuestionId`, ...).
pub fn new_id(prefix: &str) -> String {
    let mut bytes = [0u8; 10];
    rand::fill(&mut bytes);
    let mut id = prefix.to_owned();
    for b in bytes {
        id.push(BASE32[(b % 32) as usize] as char);
    }
    id
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_refs_have_the_typescript_shape() {
        let id = new_id("run_");
        assert!(
            regex::Regex::new("^run_[a-z2-7]{10}$")
                .unwrap()
                .is_match(&id)
        );
        let key = StepKey {
            run_id: "run_a".into(),
            step_id: "s".into(),
            attempt: 2,
            branch: String::new(),
        };
        assert_eq!(step_request_id(&key), "wf:run_a:s:2:");
        assert_eq!(step_wake_ref(&key), "run_a/s#2");
        let branched = StepKey {
            branch: "x".into(),
            ..key
        };
        assert_eq!(step_wake_ref(&branched), "run_a/s#2/x");
        let row = |attempt: i64, branch: &str, trigger: Option<&str>| StepRow {
            key: StepKey {
                run_id: "run_a".into(),
                step_id: "f".into(),
                attempt,
                branch: branch.into(),
            },
            task_id: None,
            status: "done".into(),
            result: None,
            error: None,
            started_at: 0.0,
            ended_at: None,
            advanced_at: None,
            trigger: trigger.map(str::to_owned),
        };
        let retried = row(4, "x", Some("retry:2:run_a/f/x#4"));
        assert_eq!(fanout_attempt(&retried), 2);
        assert_eq!(fanout_attempt(&row(3, "x", Some("run_a/s#1/@0"))), 3);
        assert_eq!(fanout_attempt(&row(3, "x", Some("retry::x"))), 3);
        assert!(speaks_for(&row(2, "", None), &retried));
        assert!(speaks_for(&row(3, "y", None), &row(2, "", None)));
        assert!(!speaks_for(&row(2, "x", None), &row(2, "", None)));
        assert_eq!(num(3.0), json!(3));
        assert_eq!(num(3.5), json!(3.5));
    }
}
