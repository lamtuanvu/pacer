//! Read-only workflow-store adapter and pure workflow attention rules.
use super::*;
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    ops::Deref,
};

// The pure rules below request tables on demand. A failed requested read is
// retained and returned before any items leave this adapter; default values are
// only scratch inputs while finishing the pure computation, never published facts.
struct FactsTable<'a, T> {
    value: OnceCell<T>,
    load: Box<dyn Fn() -> Result<T, crate::Error> + 'a>,
    error: &'a RefCell<Option<crate::Error>>,
}
impl<'a, T> FactsTable<'a, T> {
    fn new(
        error: &'a RefCell<Option<crate::Error>>,
        load: impl Fn() -> Result<T, crate::Error> + 'a,
    ) -> Self {
        Self {
            value: OnceCell::new(),
            load: Box::new(load),
            error,
        }
    }
}
impl<T: Default> Deref for FactsTable<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value.get_or_init(|| {
            // TS stops at the first uncaught source failure. Do not issue any
            // further table reads while the pure rules unwind to the boundary.
            if self.error.borrow().is_some() {
                return T::default();
            }
            match (self.load)() {
                Ok(value) => value,
                Err(error) => {
                    *self.error.borrow_mut() = Some(error);
                    T::default()
                }
            }
        })
    }
}
/// Raw store rows retain snake_case names; JSON columns are decoded at the boundary.
struct WorkflowFacts<'a> {
    runs: Vec<Value>,
    open_questions: Vec<Value>,
    steps: FactsTable<'a, Vec<Value>>,
    tasks: FactsTable<'a, HashMap<String, Value>>,
    definitions: FactsTable<'a, Vec<Value>>,
    turns: FactsTable<'a, Vec<Value>>,
    wakes: FactsTable<'a, Vec<Value>>,
    decisions: FactsTable<'a, Vec<Value>>,
    questions: FactsTable<'a, Vec<Value>>,
    work_options: FactsTable<'a, HashMap<String, Value>>,
    removed_worktrees: FactsTable<'a, HashMap<String, String>>,
}
fn rows(db: &Connection, table: &str) -> Result<Vec<Value>, crate::Error> {
    let present = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
            [table],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if !present {
        return Ok(vec![]);
    }
    let mut stmt = db.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
    let names: Vec<_> = stmt.column_names().map(|s| s.to_string()).collect();
    let rows = stmt.query_map([], |r| {
        let mut out = Map::new();
        for (i, name) in names.iter().enumerate() {
            use rusqlite::types::ValueRef;
            let value = match r.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => number(n),
                ValueRef::Text(t) => {
                    let raw = String::from_utf8_lossy(t).into_owned();
                    if matches!(
                        name.as_str(),
                        "budget" | "spent" | "result" | "def" | "record" | "conflict" | "options"
                    ) {
                        serde_json::from_str(&raw).unwrap_or(Value::Null)
                    } else {
                        json!(raw)
                    }
                }
                ValueRef::Blob(_) => Value::Null,
            };
            // TS stepFromRow collapses the stored empty branch sentinel to undefined.
            // Run optional strings likewise disappear when the persisted value is empty.
            let value = if value == ""
                && ((table == "workflow_steps" && name == "branch")
                    || (table == "workflow_runs"
                        && matches!(
                            name.as_str(),
                            "origin" | "planner" | "parent_run_id" | "letter"
                        ))) {
                Value::Null
            } else {
                value
            };
            out.insert(name.clone(), value);
        }
        Ok(Value::Object(out))
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(crate::Error::from)
}
pub(super) fn items(ctx: &Ctx) -> Result<(HashSet<String>, Vec<Value>), crate::Error> {
    let path = ctx.pacer_home.join("state/tasks.db");
    match std::fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // All workflow tables belong to one read snapshot. A failed read must never
    // authorize complete-facts pruning of a workflow generation.
    db.execute_batch("BEGIN")?;
    // TS reads liveRuns first, then its catch-protected open person questions.
    let runs = rows(&db, "workflow_runs")?;
    let open_questions = rows(&db, "workflow_questions").unwrap_or_default();
    let error = RefCell::new(None);
    let connection = &db;
    let table = |name| FactsTable::new(&error, move || rows(connection, name));
    let tasks = || -> Result<HashMap<String, Value>, crate::Error> {
        Ok(rows(&db, "tasks")?
            .into_iter()
            .map(|r| (text(&r["id"]).to_owned(), r["record"].clone()))
            .collect())
    };
    let facts = WorkflowFacts {
        runs,
        open_questions,
        steps: table("workflow_steps"),
        tasks: FactsTable::new(&error, tasks),
        removed_worktrees: FactsTable::new(&error, || {
            Ok(tasks()?
                .into_iter()
                .filter_map(|(id, t)| {
                    let path = t["worktree"]
                        .as_str()
                        .or_else(|| t["result"]["worktree"].as_str())?;
                    (!path.is_empty()
                        && !truth(&t["run"]["host"])
                        && !std::path::Path::new(path).exists())
                    .then(|| (id, path.to_owned()))
                })
                .collect())
        }),
        work_options: FactsTable::new(&error, || {
            Ok(rows(&db, "work_nodes")?
                .into_iter()
                .map(|r| (text(&r["task_id"]).to_owned(), r["options"].clone()))
                .collect())
        }),
        definitions: table("workflow_defs"),
        turns: table("workflow_turns"),
        wakes: table("workflow_wakeups"),
        decisions: table("workflow_decisions"),
        questions: table("workflow_questions"),
    };
    let askers = facts
        .open_questions
        .iter()
        .filter(|q| {
            q["status"] == "open"
                && q["answerer"] == "person"
                && matches!(text(&q["blocks"]), "step" | "branch")
        })
        .filter_map(|q| {
            q["asker_task_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect();
    let mut items = question_items(&facts, ctx.now);
    items.extend(derive(&facts, ctx.now));
    if let Some(error) = error.borrow_mut().take() {
        return Err(error);
    }
    Ok((askers, items))
}
fn live(run: &Value) -> bool {
    matches!(text(&run["status"]), "running" | "waiting")
}
fn alias<'a>(v: &'a Value, snake: &str, camel: &str) -> &'a Value {
    v.get(snake).filter(|v| !v.is_null()).unwrap_or(&v[camel])
}
fn count(v: &Value, snake: &str, camel: &str, default: f64) -> f64 {
    v[snake]
        .as_f64()
        .or_else(|| v[camel].as_f64())
        .unwrap_or(default)
}
fn clock(run: &Value, kind: &str, now: f64) -> f64 {
    let spent = &run["spent"];
    let map = alias(spent, "attention_at_by_kind", "attentionAtByKind");
    if let Some(n) = map[kind].as_f64().filter(|n| *n > 0.0) {
        return n;
    }
    if !map
        .as_object()
        .is_some_and(|m| m.values().any(|v| num(v) > 0.0))
    {
        let n = num(alias(spent, "attention_at", "attentionAt"));
        if n > 0.0 {
            return n;
        }
    }
    if num(&run["updated_at"]) != 0.0 {
        num(&run["updated_at"])
    } else {
        now
    }
}
fn subject(run: &Value) -> String {
    run_detail_subject(text(&run["title"]), text(&run["workflow"]))
}
fn stop(run: &Value, child: Option<&Value>) -> Value {
    let mut a = action(
        "Stop run",
        "run.stop",
        json!({"id":run["id"],"expect_rev":run["rev"]}),
    );
    a["style"] = json!("danger");
    a["confirm"] = json!(if let Some(child) = child {
        format!(
            "Stop run \"{}\"? This also ends its chosen workflow \"{}\".",
            subject(run),
            subject(child)
        )
    } else {
        format!("Stop run \"{}\"?", subject(run))
    });
    a
}
fn notify(kind: &str, run: &Value, at: f64, unblocks: &str, now: f64) -> &'static str {
    if matches!(kind, "budget_warn" | "budget_msg_warn")
        || (kind == "question" && unblocks == "nothing")
    {
        return "all";
    }
    if run["origin"].is_null() || run["origin"] == "human" || now - at >= CALLER_GONE_AFTER_S {
        "important"
    } else {
        "all"
    }
}
#[allow(clippy::too_many_arguments)]
fn make(
    run: &Value,
    letters: &HashMap<String, String>,
    id: String,
    kind: &str,
    severity: &str,
    title: String,
    detail: String,
    at: f64,
    notify_kind: &str,
    unblocks: &str,
    actions: Vec<Value>,
    now: f64,
) -> Value {
    let mut row = json!({"id":id,"kind":kind,"severity":severity,"repo":null,"title":title,"detail":detail,
        "raisedAt":number(at),"since":number(at),"notify":notify(notify_kind,run,at,unblocks,now),"actions":actions,
        "run":{"id":run["id"],"letter":letters.get(text(&run["id"])).cloned().unwrap_or_else(|| run_attention_letter(text(&run["id"]))),
        "title":if truth(&run["title"]) { &run["title"] } else { &run["workflow"] },
        "priority":if matches!(text(&run["priority"]),"urgent"|"background") { text(&run["priority"]) } else { "normal" }}});
    if !unblocks.is_empty() {
        row["unblocks"] = json!(unblocks);
    }
    if text(&run["origin"]).starts_with("external:") {
        row["waitingOn"] = run["origin"].clone();
    }
    row
}
impl WorkflowFacts<'_> {
    fn run(&self, id: &str) -> Option<&Value> {
        self.runs.iter().find(|r| r["id"] == id)
    }
    fn root<'a>(&'a self, run: &'a Value) -> &'a Value {
        let mut current = run;
        let mut seen = HashSet::new();
        while seen.insert(text(&current["id"])) {
            let Some(parent) = self.run(text(&current["parent_run_id"])) else {
                break;
            };
            current = parent;
        }
        current
    }
    fn steps<'a>(&'a self, run: &'a Value) -> Vec<&'a Value> {
        self.steps
            .iter()
            .filter(|s| s["run_id"] == run["id"])
            .collect()
    }
    fn definition<'a>(&'a self, run: &Value) -> Option<&'a Value> {
        self.definitions
            .iter()
            .find(|d| d["id"] == run["workflow"] && d["version"] == run["version"])
            .or_else(|| {
                self.definitions
                    .iter()
                    .filter(|d| d["id"] == run["workflow"])
                    .max_by(|a, b| num(&a["version"]).total_cmp(&num(&b["version"])))
            })
            .map(|d| &d["def"])
    }
    fn step_def<'a>(&'a self, run: &Value, row: &Value) -> Option<&'a Value> {
        self.definition(run)
            .and_then(|d| d["steps"].get(text(&row["step_id"])))
    }
    fn acting(&self, run: &Value) -> bool {
        self.turns
            .iter()
            .filter(|t| {
                t["run_id"] == run["id"] && matches!(text(&t["status"]), "starting" | "running")
            })
            .any(|t| {
                let claimed: Vec<_> = self
                    .wakes
                    .iter()
                    .filter(|w| w["turn_id"] == t["id"] && w["done_at"].is_null())
                    .collect();
                claimed.is_empty() || claimed.iter().any(|w| w["cause"] != "returned")
            })
    }
    fn wake_open(&self, root: &Value, row: &Value) -> bool {
        let key = format!("{}/{}", text(&row["run_id"]), step_key(row));
        self.wakes.iter().any(|w| {
            w["run_id"] == root["id"]
                && w["ref"] == key
                && w["done_at"].is_null()
                && matches!(text(&w["cause"]), "step_failed" | "step_invalid")
        })
    }
    fn owes(&self, run: &Value) -> bool {
        let mut decisions: Vec<_> = self
            .decisions
            .iter()
            .filter(|d| d["run_id"] == run["id"])
            .collect();
        decisions.sort_by(|a, b| {
            // Stable sort preserves the adapter's rowid order for equal timestamps.
            num(&a["at"]).total_cmp(&num(&b["at"]))
        });
        let Some(at) = decisions
            .iter()
            .rposition(|d| d["kind"] == "publish_approved" && d["actor"] == "person")
        else {
            return false;
        };
        let tip = approved_tip(text(&decisions[at]["reason"]));
        !decisions.iter().enumerate().any(|(i, d)| {
            d["kind"] == "published"
                && (i > at || (tip.is_some() && tip == approved_tip(text(&d["reason"]))))
        })
    }
    fn tree<'a>(&'a self, run: &'a Value, seen: &mut HashSet<String>) -> Vec<&'a Value> {
        if !seen.insert(text(&run["id"]).to_owned()) {
            return vec![];
        }
        let mut tree = vec![run];
        let mut chosen: HashMap<String, Vec<&Value>> = HashMap::new();
        let mut rows = self.steps(run);
        rows.sort_by(|a, b| num(&a["attempt"]).total_cmp(&num(&b["attempt"])));
        for row in rows {
            if self
                .step_def(run, row)
                .is_none_or(|d| d["type"] != "choose_workflow")
            {
                continue;
            }
            if let Some(child) = self.run(text(&row["result"]["childRunId"]))
                && child["parent_run_id"] == run["id"]
            {
                let list = chosen.entry(text(&row["step_id"]).to_owned()).or_default();
                if !list.contains(&child) {
                    list.push(child);
                }
            }
        }
        for list in chosen.values() {
            for (i, child) in list.iter().enumerate() {
                let replaced = list[i + 1..].iter().any(|later| {
                    let t = self.tree(later, &mut seen.clone());
                    !t.iter().any(|r| self.owes(r))
                        && t.iter().any(|r| {
                            self.decisions.iter().any(|d| {
                                d["run_id"] == r["id"]
                                    && d["kind"] == "publish_approved"
                                    && d["actor"] == "person"
                            })
                        })
                });
                if !replaced {
                    tree.extend(self.tree(child, seen));
                }
            }
        }
        tree
    }
    fn allowed(&self, run: &Value, row: &Value) -> (bool, bool) {
        let rows = self.steps(run);
        if row["status"] != "failed"
            || rows
                .iter()
                .any(|s| same_step(s, row) && num(&s["attempt"]) > num(&row["attempt"]))
        {
            return (false, false);
        }
        let branch = !row["branch"].is_null();
        if branch
            && (!row["advanced_at"].is_null()
                || rows.iter().any(|s| {
                    s["step_id"] == row["step_id"]
                        && s["branch"].is_null()
                        && num(&s["attempt"]) == visit(row)
                }))
        {
            return (false, false);
        }
        let retries = rows
            .iter()
            .filter(|s| {
                same_step(s, row)
                    && s["status"] == "failed"
                    && !s["advanced_at"].is_null()
                    && (!branch || visit(s) == visit(row))
                    && rows.iter().any(|later| {
                        same_step(later, s)
                            && num(&later["attempt"]) > num(&s["attempt"])
                            && (!branch || visit(later) == visit(row))
                    })
            })
            .count();
        let skip_blocked = self
            .run(text(&row["result"]["childRunId"]))
            .is_some_and(|child| {
                self.tree(child, &mut HashSet::new())
                    .iter()
                    .any(|r| self.owes(r))
            });
        (retries < 3, !skip_blocked)
    }
    fn open_failed<'a>(&'a self, run: &'a Value) -> Vec<&'a Value> {
        let rows = self.steps(run);
        rows.iter()
            .filter(|row| {
                row["status"] == "failed"
                    && !rows.iter().any(|other| {
                        same_step(other, row) && num(&other["attempt"]) > num(&row["attempt"])
                    })
            })
            .copied()
            .collect()
    }
    fn busy(&self, run: &Value, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(text(&run["id"]).to_owned()) {
            return false;
        }
        let _definition = self.definition(run);
        let rows = self.steps(run);
        let open: Vec<_> = rows
            .iter()
            .filter(|s| matches!(text(&s["status"]), "running" | "waiting"))
            .collect();
        for row in &open {
            let kind = self
                .step_def(run, row)
                .map(|d| text(&d["type"]))
                .unwrap_or("");
            if !matches!(kind, "choose_workflow" | "generate") {
                return true;
            }
            let Some(child) = self
                .run(text(&row["result"]["childRunId"]))
                .filter(|r| live(r))
            else {
                return true;
            };
            if kind == "generate"
                && (self.busy(child, seen)
                    || self
                        .steps(child)
                        .iter()
                        .any(|s| s["status"] == "failed" && !truth(&s["advanced_at"])))
            {
                return true;
            }
        }
        self.questions.iter().any(|q| {
            q["run_id"] == run["id"]
                && q["status"] == "open"
                && (q["answerer"] == "orchestrator"
                    || (q["asker_kind"] == "orchestrator"
                        && matches!(text(&q["blocks"]), "step" | "branch")))
        }) || (open.is_empty() && self.open_failed(run).is_empty())
    }
}
fn approved_tip(reason: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?i)\btip=([0-9a-f]{40,64})\b").ok()?;
    Some(re.captures(reason)?.get(1)?.as_str().to_ascii_lowercase())
}
fn same_step(a: &Value, b: &Value) -> bool {
    a["step_id"] == b["step_id"] && a["branch"] == b["branch"]
}
fn visit(row: &Value) -> f64 {
    text(&row["trigger"])
        .strip_prefix("retry:")
        .and_then(|s| s.split_once(':'))
        .and_then(|(n, _)| n.parse().ok())
        .unwrap_or_else(|| num(&row["attempt"]))
}
fn step_key(row: &Value) -> String {
    format!(
        "{}#{}{}",
        text(&row["step_id"]),
        stringify(&row["attempt"]),
        if truth(&row["branch"]) {
            format!("/{}", text(&row["branch"]))
        } else {
            String::new()
        }
    )
}
fn step_name(row: &Value) -> String {
    format!(
        "{}{}",
        text(&row["step_id"]),
        if truth(&row["branch"]) {
            format!("/{}", text(&row["branch"]))
        } else {
            String::new()
        }
    )
}
fn failed_reason(error: &str) -> String {
    let collapsed = collapse_newlines(error);
    let raw = trim_shared_whitespace(&collapsed);
    if raw.is_empty() || raw.eq_ignore_ascii_case("failed") {
        return "It stopped with no further detail.".into();
    }
    let mut raw = clip_code_points(raw, 80, true);
    if raw.starts_with(|c: char| c.is_ascii_lowercase()) && !raw.ends_with(['.', '!', '?', '…']) {
        raw.replace_range(..1, &raw[..1].to_ascii_uppercase());
    }
    if !raw.ends_with(['.', '!', '?', '…']) {
        raw.push('.');
    }
    raw
}
fn skip(f: &WorkflowFacts, run: &Value, root: &Value, row: &Value, params: &Value) -> Value {
    let name = step_name(row);
    let subject = subject(root);
    let dismiss = !row["branch"].is_null() && !text(&row["error"]).starts_with("review");
    let note = if dismiss {
        f.step_def(run, row)
            .map(|d| {
                if d["type"] != "fanout" {
                    String::new()
                } else if d["join"] == "any" {
                    " If no other branch succeeds, the run fails.".into()
                } else if d["join"] == "settled" {
                    " The other branches carry on; the run fails only if every branch fails.".into()
                } else if d["join"] == "all" {
                    " All branches must succeed, or the run fails.".into()
                } else if let Some(n) = d["join"]["quorum"].as_u64() {
                    format!(
                        " At least {n} branch{} must succeed, or the run fails.",
                        if n == 1 { "" } else { "es" }
                    )
                } else {
                    String::new()
                }
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    let mut a = action(
        if dismiss {
            "Dismiss failure"
        } else {
            "Skip step"
        },
        "step.skip",
        params.clone(),
    );
    a["confirm"] = json!(if dismiss {
        format!(
            "Dismiss failed step \"{name}\" of {subject}? The branch stays failed and can no longer be retried.{note}"
        )
    } else if f.owes(run) {
        format!(
            "Skip step \"{name}\" of {subject}? Skipping does not publish; you will be asked to approve publishing again."
        )
    } else {
        format!("Skip step \"{name}\" of {subject}? The run continues as if it had finished.")
    });
    a
}
fn recovery(row: &Value, subject: &str, reason: &str, allowed: (bool, bool)) -> String {
    let dismiss = !row["branch"].is_null() && !text(&row["error"]).starts_with("review");
    let guidance = match allowed {
        (true,true) if dismiss => "Retry it, or dismiss it. If dismissed, the branch stays failed and can no longer be retried.".into(),
        (true,true) => "Retry it, or skip it to continue.".into(),
        (_,true) => format!("{}; retries are spent.",if dismiss { "Dismiss it" } else { "Skip it" }),
        _ => "Retry it.".into(),
    };
    format!("{subject}. {reason} {guidance}")
}
fn gate_title(words: &str, run: &Value, letters: &HashMap<String, String>) -> String {
    let suffix = format!(
        " · run {}",
        letters
            .get(text(&run["id"]))
            .cloned()
            .unwrap_or_else(|| run_attention_letter(text(&run["id"])))
    );
    format!(
        "{}{suffix}",
        clip_code_points(words, 80 - suffix.chars().count(), true)
    )
}
fn code_step(def: &Value) -> bool {
    if matches!(text(&def["role"]), "orchestrator" | "reviewer") || def["code"] == false {
        return false;
    }
    def["code"] == true
        || matches!(
            text(&def["kind"]),
            "boilerplate"
                | "tests"
                | "rename"
                | "migration"
                | "feature"
                | "debug"
                | "refactor"
                | "performance"
                | "docs"
                | "unfamiliar-code"
        )
}
fn derive(f: &WorkflowFacts, now: f64) -> Vec<Value> {
    let live_runs: Vec<_> = f.runs.iter().filter(|r| live(r)).collect();
    let letters = crate::runs::resolve_run_letters(
        &live_runs
            .iter()
            .map(|r| {
                (
                    text(&r["id"]).to_owned(),
                    num(&r["created_at"]),
                    r["letter"].as_str().map(str::to_owned),
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut items = Vec::new();
    for run in live_runs {
        let root = f.root(run);
        step_items(f, run, root, &letters, now, &mut items);
        conflict_items(f, run, &letters, now, &mut items);
        if root["orchestrator_state"] != "blocked" && root["orchestrator_state"] != "retrying" {
            let _acting = f.acting(root);
        }
        if truth(&run["parent_run_id"]) {
            continue;
        }
        let budget = &run["budget"];
        let spent = &run["spent"];
        let planning = count(budget, "orchestrator_turns", "orchestratorTurns", 60.0);
        let messages = count(budget, "message_turns", "messageTurns", 20.0);
        let used = count(spent, "orchestrator_turns", "orchestratorTurns", 0.0);
        let sent = count(spent, "message_turns", "messageTurns", 0.0);
        let raw = text(&run["title"]).trim();
        let subject = if raw.is_empty() {
            "A workflow run".into()
        } else {
            format!(
                "Workflow \"{}\"",
                clip_code_points(raw.split(['\r', '\n']).next().unwrap_or(raw), 60, true)
            )
        };
        let blocked = run["orchestrator_state"] == "blocked";
        let budget_blocked = blocked
            && used >= planning
            && (alias(spent, "blocked_by", "blockedBy") == "budget"
                || run["reason"] == "turn budget spent");
        if blocked && !budget_blocked {
            let unresolved = alias(spent, "blocked_by", "blockedBy") == "unresolved"
                || text(&run["reason"]).contains("unresolved");
            let key = if unresolved {
                "unresolved_wake"
            } else {
                "orchestrator_failed"
            };
            let mut actions = vec![action(
                "Retry now",
                "run.retry_orchestrator",
                json!({"id":run["id"],"expect_rev":run["rev"]}),
            )];
            let current = run["planner"].as_str().unwrap_or("claude-code");
            let (target, name) = if current == "claude-code" {
                ("codex", "Codex")
            } else {
                ("claude-code", "Claude Code")
            };
            actions.push(action(
                &format!("Switch to {name}"),
                "run.set_planner",
                json!({"id":run["id"],"expect_rev":run["rev"],"planner":target}),
            ));
            actions.push(stop(run, None));
            items.push(make(
                run,
                &letters,
                format!("{key}:{}", text(&run["id"])),
                "orchestrator_failed",
                "blocked",
                format!(
                    "{subject} {}",
                    if unresolved {
                        "is waiting for a restart"
                    } else {
                        "stopped"
                    }
                ),
                if unresolved {
                    "Nothing it did resolved what it was waiting for. Retry now."
                } else {
                    "The planner failed several times in a row. Retry now."
                }
                .into(),
                clock(run, key, now),
                key,
                "",
                actions,
                now,
            ));
            continue;
        }
        for (is_message, cap, used) in [(false, planning, used), (true, messages, sent)] {
            if is_message && blocked {
                continue;
            }
            if !(budget_blocked && !is_message) && (cap <= 0.0 || used / cap < 0.8) {
                continue;
            }
            let exhausted = (budget_blocked && !is_message) || used >= cap;
            let key = match (is_message, exhausted) {
                (false, true) => "budget_spent",
                (false, false) => "budget_warn",
                (true, true) => "budget_msg_spent",
                (true, false) => "budget_msg_warn",
            };
            let mut params = json!({"id":run["id"],"expect_rev":run["rev"]});
            params[if is_message {
                "message_turns"
            } else {
                "orchestrator_turns"
            }] = number(cap + 20.0);
            let mut raise = action(
                if is_message {
                    "Add 20 messages"
                } else {
                    "Add 20 planning steps"
                },
                "run.set_budget",
                params,
            );
            raise["style"] = json!("primary");
            let mut actions = vec![raise];
            if exhausted {
                actions.push(stop(run, None));
            }
            let noun = if is_message { "message" } else { "planning" };
            let units = if is_message {
                "messages"
            } else {
                "planning steps"
            };
            let at = clock(run, key, now);
            let mut row = make(
                run,
                &letters,
                format!("{key}:{}", text(&run["id"])),
                "question",
                if exhausted { "decide" } else { "problem" },
                format!(
                    "{subject} {} its {noun} budget",
                    if exhausted {
                        "used"
                    } else {
                        "has used most of"
                    }
                ),
                if exhausted {
                    format!("Add 20 {units}.")
                } else {
                    format!(
                        "Used {} of {} {units}.",
                        stringify(&number(used)),
                        stringify(&number(cap))
                    )
                },
                at,
                key,
                "",
                actions,
                now,
            );
            if !exhausted {
                row.as_object_mut().map(|o| o.remove("waitingOn"));
            }
            items.push(row);
        }
    }
    publish_items(f, &letters, now, &mut items);
    sort(&mut items);
    items
}
fn step_items(
    f: &WorkflowFacts,
    run: &Value,
    root: &Value,
    letters: &HashMap<String, String>,
    now: f64,
    items: &mut Vec<Value>,
) {
    for row in f.steps(run) {
        let task = if truth(&row["task_id"]) {
            f.tasks.get(text(&row["task_id"])).unwrap_or(&Value::Null)
        } else {
            &Value::Null
        };
        let at = if row["ended_at"].is_null() {
            num(&row["started_at"])
        } else {
            num(&row["ended_at"])
        };
        let name = step_name(row);
        let subject = subject(root);
        let mut params = json!({"id":run["id"],"step":row["step_id"],"expect_rev":run["rev"]});
        if !row["branch"].is_null() {
            params["branch"] = row["branch"].clone();
        }
        let latest = !f
            .steps(run)
            .iter()
            .any(|s| same_step(s, row) && num(&s["attempt"]) > num(&row["attempt"]));
        let allowed = f.allowed(run, row);
        let failed = allowed != (false, false);
        let missing = array(&task["toolRoute"]["missing"]);
        if latest && !missing.is_empty() && (row["status"] == "running" || failed) {
            let mut open = open("Open run", json!({"view":"run","id":root["id"]}));
            open["style"] = json!("primary");
            let mut actions = vec![open];
            if allowed.0 {
                actions.push(action("Retry step", "step.retry", params.clone()));
            }
            if allowed.1 {
                actions.push(skip(f, run, root, row, &params));
            }
            let why = text(&task["toolRoute"]["why"]);
            let detail =
                if failed && !row["branch"].is_null() && !text(&row["error"]).starts_with("review")
                {
                    recovery(row, &subject, &failed_reason(why), allowed)
                } else {
                    format!("{subject}. {why}")
                };
            let mut item = make(
                root,
                letters,
                format!("missing_tool:{}:{}", text(&run["id"]), step_key(row)),
                "orchestrator_failed",
                "blocked",
                clip_code_points(
                    &format!(
                        "Step \"{name}\" is missing {}",
                        missing.iter().map(text).collect::<Vec<_>>().join(", ")
                    ),
                    80,
                    true,
                ),
                detail,
                at,
                "orchestrator_failed",
                "run",
                actions,
                now,
            );
            item.as_object_mut().map(|o| o.remove("waitingOn"));
            items.push(item);
        } else if failed
            && !matches!(text(&root["orchestrator_state"]), "blocked" | "retrying")
            && !f.acting(root)
            && !f.wake_open(root, row)
        {
            let mut actions = vec![];
            if allowed.0 {
                let mut retry = action("Retry step", "step.retry", params.clone());
                retry["style"] = json!("primary");
                actions.push(retry);
            }
            if allowed.1 {
                actions.push(skip(f, run, root, row, &params));
            }
            items.push(make(
                root,
                letters,
                format!("step_failed:{}:{}", text(&run["id"]), step_key(row)),
                "orchestrator_failed",
                "blocked",
                clip_code_points(&format!("Step \"{name}\" failed"), 80, true),
                recovery(row, &subject, &failed_reason(text(&row["error"])), allowed),
                at,
                "question",
                "run",
                actions,
                now,
            ));
        }
        if row["status"] == "waiting" && row["result"]["adoptError"].is_string() {
            let mut open = open("Open run", json!({"view":"run","id":root["id"]}));
            open["style"] = json!("primary");
            let mut item = make(
                root,
                letters,
                format!("run_review:adopt:{}", text(&row["result"]["childRunId"])),
                "orchestrator_failed",
                "blocked",
                gate_title(
                    "Code from a sub-workflow cannot reach the run branch",
                    root,
                    letters,
                ),
                format!(
                    "{subject}. pacer keeps trying, and the run waits until it works. Open the run to see where it stopped."
                ),
                num(&row["started_at"]),
                "question",
                "run",
                vec![open, stop(run, None)],
                now,
            );
            item["notify"] = json!(notify("question", run, num(&row["started_at"]), "run", now));
            item.as_object_mut().map(|o| o.remove("waitingOn"));
            item["gate"] = json!({"kind":"adoption","technical":format!("Step {}: {}",text(&row["step_id"]),clip_code_points(&collapse_newlines(text(&row["result"]["adoptError"])),200,true))});
            items.push(item);
        }
        let code = f
            .step_def(run, row)
            .is_some_and(|d| match text(&d["type"]) {
                "agent" => code_step(d),
                "fanout" => !row["branch"].is_null() && code_step(&d["each"]),
                _ => false,
            });
        if row["status"] == "waiting"
            && !row["task_id"].is_null()
            && !row["result"].is_null()
            && code
            && matches!(text(&task["state"]), "done" | "partial")
            && !truth(&task["review"])
            && !truth(&task["retriedBy"])
        {
            let conflict = array(&branch_owner(f, run)["conflict"])
                .iter()
                .find(|c| c["taskId"] == task["id"])
                .cloned();
            let stuck = conflict.is_some() || root["orchestrator_state"] == "blocked";
            let mut accept = action(
                "Accept",
                "task.review",
                json!({"id":task["id"],"verdict":"accept","expect_rev":task["rev"]}),
            );
            accept["confirm"] = json!(if conflict.is_some() {
                "Accept now? This merges the task's branch into the run branch."
            } else {
                "Accept and merge these changes into the run branch?"
            });
            accept["style"] = json!("primary");
            let mut reject = action(
                "Reject",
                "task.review",
                json!({"id":task["id"],"verdict":"reject","expect_rev":task["rev"]}),
            );
            reject["confirm"] =
                json!("Reject these changes? They are not merged and the step fails.");
            reject["style"] = json!("danger");
            let mut actions = vec![accept, reject];
            // Continuability is captured by the store adapter, never probed by the pure rules.
            let gone = f.removed_worktrees.get(text(&task["id"]));
            let work = conflict
                .as_ref()
                .and_then(|_| f.work_options.get(text(&task["id"])));
            let can_continue = task["interactionMode"] != "conversation"
                && truth(&task["run"])
                && (truth(&task["run"]["agentSession"])
                    || text(&task["run"]["executor"]).contains("opencode"));
            let sendable = conflict.is_some()
                && can_continue
                && !truth(&task["dismissed"])
                && gone.is_none()
                && work.is_none_or(|w| {
                    array(&task["attempts"]).len() < w["maxAttempts"].as_u64().unwrap_or(3) as usize
                });
            let branch = text(&branch_owner(f, run)["branch"]);
            if sendable {
                let mut send = action(
                    "Send back to resolve",
                    "task.review",
                    json!({"id":task["id"],"verdict":"send_back","expect_rev":task["rev"],"note":format!("Merge {branch} into your branch, resolve the conflicts and commit.")}),
                );
                send["style"] = json!("primary");
                actions[0].as_object_mut().map(|o| o.remove("style"));
                actions.insert(0, send);
            }
            let at = task["settledAt"]
                .as_f64()
                .unwrap_or_else(|| num(&row["started_at"]));
            let mut item = make(
                root,
                letters,
                format!("run_review:{}", text(&task["id"])),
                "review",
                if stuck { "blocked" } else { "decide" },
                gate_title(
                    &format!(
                        "{} step \"{name}\"",
                        if conflict.is_some() {
                            "Merge conflict in"
                        } else {
                            "Review the changes from"
                        }
                    ),
                    root,
                    letters,
                ),
                if conflict.is_some() {
                    format!(
                        "{subject}. Accepting hit a merge conflict, so nothing was merged. {}, then accept.",
                        if sendable {
                            "Send it back to resolve it, or merge the run branch in the task's worktree and commit"
                        } else {
                            if gone.is_some() {
                                "The task's worktree was removed: add one for its branch, merge the run branch there and commit"
                            } else {
                                "Merge the run branch in the task's worktree and commit"
                            }
                        }
                    )
                } else {
                    format!(
                        "{subject}. Accepting merges the changes into the run branch and the run continues. Uncommitted work is refused."
                    )
                },
                at,
                "question",
                "run",
                actions,
                now,
            );
            item["notify"] = json!(notify(
                "question",
                root,
                at,
                if stuck { "run" } else { "nothing" },
                now
            ));
            item["taskId"] = task["id"].clone();
            item["gate"] = if let Some(conflict) = conflict {
                let mut commands = if let Some(path) = gone {
                    let basename = std::path::Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    let dir = format!("../resolve-{}", text(&task["id"]));
                    vec![
                        "git worktree prune".into(),
                        format!("git worktree add {dir} pacer/{basename}"),
                        format!("git -C {dir} merge {branch}"),
                        format!("git -C {dir} commit"),
                    ]
                } else {
                    vec![format!("git merge {branch}"), "git commit".into()]
                };
                commands.push(format!("pacer review {} --accept", text(&task["id"])));
                json!({"kind":"step_conflict","recordId":conflict["resolutionTaskId"],"commands":commands})
            } else {
                json!({"kind":"step_review"})
            };
            items.push(item);
        }
    }
}
fn branch_owner<'a>(f: &'a WorkflowFacts, run: &'a Value) -> &'a Value {
    let mut current = run;
    let mut seen = HashSet::new();
    while !truth(&current["branch"]) && seen.insert(text(&current["id"])) {
        let Some(parent) = f.run(text(&current["parent_run_id"])) else {
            break;
        };
        current = parent;
    }
    current
}
fn conflict_items(
    f: &WorkflowFacts,
    run: &Value,
    letters: &HashMap<String, String>,
    now: f64,
    items: &mut Vec<Value>,
) {
    for entry in array(&run["conflict"]) {
        let task_id = text(&entry["taskId"]);
        if !task_id.starts_with("base:") && !task_id.starts_with("child:") {
            continue;
        }
        let record = text(&entry["resolutionTaskId"]);
        let base = task_id.strip_prefix("base:");
        let task = f.tasks.get(record).unwrap_or(&Value::Null);
        let at = task["createdAt"]
            .as_f64()
            .filter(|n| *n > 0.0)
            .unwrap_or_else(|| clock(run, &format!("branch_conflict:{record}"), now));
        let mut actions = vec![];
        if base.is_some() {
            let mut a = action(
                "Try the update again",
                "run.sync_base",
                json!({"id":run["id"],"expect_rev":run["rev"]}),
            );
            a["style"] = json!("primary");
            actions.push(a);
        }
        if !task["rev"].is_null() {
            let mut a = action(
                "Accept the resolution",
                "task.review",
                json!({"id":record,"verdict":"accept","expect_rev":task["rev"]}),
            );
            a["confirm"] = json!(format!(
                "Accept the merge you committed on pacer/{record}? This merges it into the run branch."
            ));
            if base.is_none() {
                a["style"] = json!("primary");
            }
            actions.push(a);
        }
        let mut item = make(
            run,
            letters,
            format!("run_review:{record}"),
            "review",
            "blocked",
            gate_title(
                &base
                    .map(|b| format!("Merge conflict: update from {b}"))
                    .unwrap_or_else(|| "Merge conflict: sub-workflow changes".into()),
                run,
                letters,
            ),
            format!(
                "{}, and publishing waits. {} it by hand with the commands, run in the repository, then accept.",
                base.map(|b| format!("Updating the run branch from {b} conflicts"))
                    .unwrap_or_else(
                        || "A sub-workflow's changes conflict with the run branch".into()
                    ),
                if base.is_some() {
                    "Try the update again after the branches change, or resolve"
                } else {
                    "Resolve"
                }
            ),
            at,
            "question",
            "run",
            actions,
            now,
        );
        item["taskId"] = json!(record);
        item["gate"] = json!({"kind":"branch_conflict","recordId":record,"commands":[format!("git worktree add ../resolve-{record} -b pacer/{record} {}",text(&run["branch"])),format!("git -C ../resolve-{record} merge {}",text(&entry["branch"])),format!("git -C ../resolve-{record} commit"),format!("pacer review {record} --accept")]});
        items.push(item);
    }
}
fn publish_items(
    f: &WorkflowFacts,
    letters: &HashMap<String, String>,
    now: f64,
    items: &mut Vec<Value>,
) {
    let mut roots = HashSet::new();
    for run in f.runs.iter().filter(|r| live(r)) {
        let root = f.root(run);
        if !roots.insert(text(&root["id"])) {
            continue;
        }
        let tree: Vec<_> = f
            .runs
            .iter()
            .filter(|r| f.root(r)["id"] == root["id"])
            .collect();
        if tree
            .iter()
            .filter(|r| live(r))
            .any(|r| f.busy(r, &mut HashSet::new()))
        {
            continue;
        }
        // TS unpublishedApprovalInTree asks the root before walking children.
        if !f.owes(root) && !f.tree(root, &mut HashSet::new()).iter().any(|r| f.owes(r)) {
            continue;
        }
        for run in tree.iter().filter(|r| live(r)) {
            let failed = f.open_failed(run);
            if failed.is_empty() {
                continue;
            }
            let at = failed
                .iter()
                .map(|s| {
                    s["ended_at"]
                        .as_f64()
                        .unwrap_or_else(|| num(&s["started_at"]))
                })
                .fold(0.0, f64::max);
            let at = if at > 0.0 { at } else { now };
            let can_act = !matches!(text(&root["orchestrator_state"]), "blocked" | "retrying")
                && !f.acting(root)
                && !truth(&run["parent_run_id"]);
            let retry = can_act
                && failed
                    .iter()
                    .any(|s| f.allowed(run, s).0 && !f.wake_open(root, s));
            let skip = can_act
                && failed
                    .iter()
                    .any(|s| f.allowed(run, s).1 && !f.wake_open(root, s));
            let guidance = if retry {
                "Retry the failed step, or stop the run."
            } else if skip {
                "Skip the failed step, or stop the run."
            } else {
                "Stop the run."
            };
            let subject = subject(run);
            items.push(make(
                run,
                letters,
                format!("publish_hold:{}", text(&run["id"])),
                "publish_hold",
                "blocked",
                gate_title(
                    &format!("{subject} was approved for publishing and has not been published"),
                    run,
                    letters,
                ),
                format!(
                    "{subject}. Publishing did not happen, so this run cannot finish. {guidance}"
                ),
                at,
                "question",
                "run",
                vec![stop(
                    root,
                    if root["id"] == run["id"] {
                        None
                    } else {
                        Some(run)
                    },
                )],
                now,
            ));
        }
    }
}

fn question_items(f: &WorkflowFacts, now: f64) -> Vec<Value> {
    let letters = crate::runs::resolve_run_letters(
        &f.runs
            .iter()
            .filter(|r| live(r))
            .map(|r| {
                (
                    text(&r["id"]).to_owned(),
                    num(&r["created_at"]),
                    r["letter"].as_str().map(str::to_owned),
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut items = Vec::new();
    for q in &f.open_questions {
        if q["status"] != "open" || q["answerer"] != "person" {
            continue;
        }
        let Some(run) = f.run(text(&q["run_id"])).filter(|r| live(r)) else {
            continue;
        };
        let id = text(&q["id"]).to_owned();
        let run_id = text(&q["run_id"]).to_owned();
        let step_id = text(&q["step_id"]).to_owned();
        let asker_kind = text(&q["asker_kind"]).to_owned();
        let answer_type = text(&q["answer_type"]).to_owned();
        let blocks = text(&q["blocks"]).to_owned();
        let text_body = text(&q["text"]).to_owned();
        let attempt = num(&q["attempt"]);
        let rev = num(&q["rev"]) as i64;
        let created_at = num(&q["created_at"]);
        let branch = q["branch"].as_str().map(str::to_owned);
        let asker_task_id = q["asker_task_id"].as_str().map(str::to_owned);
        let recommended = q["recommended"].as_str().map(str::to_owned);
        let artifact = q["artifact"].as_str().map(str::to_owned);
        let suggested = q["suggested"].as_str().map(str::to_owned);
        let title = text(&run["title"]).to_owned();
        let workflow = text(&run["workflow"]).to_owned();
        let priority = run["priority"].as_str().map(str::to_owned);
        let letter = run["letter"].as_str().map(str::to_owned);
        let origin = run["origin"].as_str().map(str::to_owned);
        let unblocks = match blocks.as_str() {
            "branch" => "branch",
            "nothing" => "nothing",
            _ => "run",
        };
        let severity = if unblocks == "nothing" {
            "decide"
        } else {
            "blocked"
        };
        // Item `run.title` keeps the stored value (or workflow when empty) — matches
        // TS `run.title || run.workflow`. Detail subject is separately normalised (I-2).
        let run_title = if title.is_empty() {
            workflow.clone()
        } else {
            title.clone()
        };
        let detail_subject = run_detail_subject(&title, &workflow);
        let at = if created_at > 0.0 { created_at } else { now };
        // Mirrors TS notifyLevelForRun("question", run, now, {since, unblocks}).
        // Children inherit the root's origin, so origin alone answers ownership.
        // A NULL origin is a pre-upgrade run: blocking items were always
        // important before origin existed, so it stays human-owned. New runs
        // always record an origin; `unknown:<id>` is not human-owned.
        let human_owned = matches!(origin.as_deref(), None | Some("human"));
        let waiting_on = origin.as_deref().filter(|o| o.starts_with("external:"));
        let notify = if unblocks == "nothing" {
            "all"
        } else if human_owned || now - at >= CALLER_GONE_AFTER_S {
            "important"
        } else {
            "all"
        };
        let parsed_options = q["options"].as_array().cloned();
        let recommended_val = recommended.filter(|s| !s.is_empty());
        let mut actions = run_question_actions(
            &id,
            rev,
            &answer_type,
            parsed_options.as_deref(),
            recommended_val.as_deref(),
        );
        if asker_kind == "human_step" {
            confirm_human_answers(&mut actions, &text_body);
        }
        let item_title = run_question_title(&text_body);
        let detail = run_question_detail(
            &asker_kind,
            &answer_type,
            parsed_options.as_deref(),
            recommended_val.as_deref(),
            &detail_subject,
            &text_body,
        );
        let mut question = Map::new();
        question.insert("id".into(), json!(id));
        question.insert("text".into(), json!(text_body));
        question.insert("answerType".into(), json!(answer_type));
        question.insert("blocks".into(), json!(blocks));
        question.insert("rev".into(), number(rev as f64));
        question.insert("askerKind".into(), json!(asker_kind));
        if let Some(opts) = &parsed_options {
            question.insert("options".into(), Value::Array(opts.clone()));
        }
        if let Some(v) = &recommended_val {
            question.insert("recommended".into(), json!(v));
        }
        if let Some(v) = artifact.filter(|s| !s.is_empty()) {
            question.insert("artifact".into(), json!(v));
        }
        if let Some(v) = suggested.filter(|s| !s.is_empty()) {
            question.insert("suggested".into(), json!(v));
        }
        if let Some(v) = asker_task_id.filter(|s| !s.is_empty()) {
            question.insert("askerTaskId".into(), json!(v));
        }
        if let Some(v) = branch.filter(|s| !s.is_empty()) {
            question.insert("branch".into(), json!(v));
        }
        // Key order matches TS `runQuestionItem` for byte-identical stringify.
        let mut obj = Map::new();
        obj.insert("id".into(), json!(format!("question:{id}")));
        obj.insert("kind".into(), json!("question"));
        obj.insert("severity".into(), json!(severity));
        obj.insert("repo".into(), Value::Null);
        obj.insert("title".into(), json!(item_title));
        obj.insert("detail".into(), json!(detail));
        obj.insert("raisedAt".into(), number(at));
        obj.insert("since".into(), number(at));
        obj.insert("notify".into(), json!(notify));
        if let Some(caller) = waiting_on {
            obj.insert("waitingOn".into(), json!(caller));
        }
        // A run held for a publication that did not happen can also be stopped.
        // Stop the root of the choose chain (mirrors TS): stopping only the held
        // child would leave the parent waiting with no attention item.
        let mut actions = actions;
        if asker_kind == "human_step"
            && f.steps.iter().any(|s| {
                s["run_id"] == run_id
                    && s["step_id"] == step_id
                    && num(&s["attempt"]) == attempt
                    && text(&s["trigger"]).starts_with("publish-hold:")
            })
            && let Some(list) = actions.as_array_mut()
        {
            let root = f.root(run);
            list.push(stop(root, (root["id"] != run["id"]).then_some(run)));
        }
        obj.insert("actions".into(), actions);
        obj.insert("unblocks".into(), json!(unblocks));
        let prio = match priority.as_deref() {
            Some("urgent") => "urgent",
            Some("background") => "background",
            _ => "normal",
        };
        let letter_val = letters
            .get(&run_id)
            .cloned()
            .or_else(|| {
                letter
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| run_attention_letter(&run_id));
        obj.insert(
            "run".into(),
            json!({
                "id":run_id,
                "letter":letter_val,
                "title":run_title,
                "priority":prio
            }),
        );
        obj.insert("question".into(), Value::Object(question));
        items.push(Value::Object(obj));
    }
    sort(&mut items);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_read_failure_is_not_an_authoritative_empty_generation()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().join("pacer"),
            Default::default(),
            1000.0,
        );
        std::fs::create_dir_all(ctx.pacer_home.join("state"))?;
        let db = Connection::open(ctx.pacer_home.join("state/tasks.db"))?;
        db.execute_batch("CREATE TABLE workflow_runs(id TEXT); BEGIN EXCLUSIVE;")?;
        assert!(
            items(&ctx).is_err(),
            "a locked store must abort facts, not prune workflow state"
        );
        db.execute_batch("ROLLBACK")?;
        assert!(items(&ctx)?.1.is_empty());
        Ok(())
    }
}
