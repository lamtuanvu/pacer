//! Snapshot reads and pure liveness analysis (`src/messaging/liveness.ts`).
use super::{Result, number, text};
use crate::msg_ops::{is_closed, truthy};
use pacer_config::strategy::load_strategy;
use pacer_foundation::Ctx;
use pacer_store::{TaskFilter, TaskStore, awaits_answer, messages};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct Task {
    pub value: Value,
    pub node: String,
    pub parent: Option<String>,
    pub depth: usize,
    pub work: bool,
    pub progress: f64,
    pub silent_since: f64,
    pub held: bool,
    pub planner: bool,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub tasks: Vec<Task>,
    pub unread: Vec<Value>,
    pub questions: Vec<Value>,
    pub no_progress_s: f64,
    pub idle_after_s: f64,
    pub retry_delivery: bool,
    pub pending_live_answers: BTreeSet<String>,
}
#[derive(Clone, Debug)]
pub struct Stall {
    pub node: String,
    pub reason: &'static str,
    pub blocking: Vec<String>,
    pub waiting_on: Option<String>,
    pub deepest: Option<String>,
}
impl Stall {
    fn new(node: &str, reason: &'static str, blocking: Vec<String>) -> Self {
        Self {
            node: node.into(),
            reason,
            blocking,
            waiting_on: None,
            deepest: None,
        }
    }
}
pub fn owes_decision(t: &Value) -> bool {
    matches!(
        text(t, "state"),
        "done" | "partial" | "failed" | "limit" | "needs_input"
    ) && [
        "review",
        "retriedBy",
        "dismissed",
        "reviewRequest",
        "resolved",
    ]
    .iter()
    .all(|k| !truthy(t.get(*k)))
        && text(t, "origin").starts_with("external:")
}
fn open_question(t: &Value) -> bool {
    t["question"].is_object() && t["question"].get("answer").is_none()
}
fn silent(t: &Value) -> bool {
    text(t, "interactionMode") != "conversation"
        && text(t, "state") == "running"
        && !truthy(t.pointer("/progress/controlled"))
        && !truthy(t.pointer("/run/takeover"))
        && t.pointer("/progress/phase").and_then(Value::as_str) == Some("needs-input")
}
fn active(t: &Value) -> bool {
    matches!(text(t, "state"), "queued" | "running") || truthy(t.get("pendingTurn"))
}
fn waits(t: &Value, m: &Value) -> bool {
    let ended = t["attempts"]
        .as_array()
        .and_then(|a| a.last())
        .map_or(0.0, |a| number(a, "endedAt", 0.0));
    awaits_answer(t)
        && (text(m, "from") == "broker"
            || text(m, "requestId").starts_with("report:")
            || text(m, "requestId").starts_with("held:")
            || text(m, "requestId").starts_with("undelivered:")
            || number(m, "createdAt", 0.0) < number(t, "settledAt", 0.0).max(ended))
}
pub fn build(ctx: &Ctx, store: &mut TaskStore) -> Result<Snapshot> {
    messages::ensure_schema(store)?;
    let values = store.list(&TaskFilter {
        states: Some(&[
            "queued",
            "running",
            "done",
            "partial",
            "failed",
            "limit",
            "needs_input",
        ]),
        updated_since: Some(ctx.now - 7.0 * 86400.0),
        ..Default::default()
    })?;
    let tables: BTreeSet<String> = store
        .connection()?
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut pending_live_answers = BTreeSet::new();
    if [
        "workflow_live_answers",
        "workflow_live_closed",
        "workflow_turns",
    ]
    .iter()
    .all(|t| tables.contains(*t))
    {
        pending_live_answers=store.connection()?.prepare("SELECT a.message_id FROM workflow_live_answers a JOIN messages m ON m.id=a.message_id JOIN workflow_turns t ON t.id=a.turn_id WHERE m.status='pending' AND t.status IN ('starting','running') AND NOT EXISTS(SELECT 1 FROM workflow_live_closed c WHERE c.turn_id=t.id) AND t.rowid=(SELECT MIN(t2.rowid) FROM workflow_turns t2 WHERE t2.task_id=t.task_id AND t2.status IN ('starting','running'))")?.query_map([],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
    }
    let mut tasks = Vec::new();
    #[cfg(feature = "test-seams")]
    let progress_override = std::fs::read(ctx.pacer_home.join(".test-broker-progress.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null);
    for value in values.into_iter().filter(|t| !is_closed(t)) {
        #[cfg(feature = "test-seams")]
        let value = {
            let mut value = value;
            let id = text(&value, "id").to_owned();
            if let Some(progress) = progress_override.get(&id) {
                value["progress"] = progress.clone();
            }
            value
        };
        let id = text(&value, "id");
        let node = format!("task:{id}");
        let parent = messages::parent_of(store, &node)?;
        let mut p = parent.clone();
        let mut depth = 0;
        while let Some(ref n) = p {
            if messages::task_of(n).is_none() || depth == 64 {
                break;
            }
            depth += 1;
            p = messages::parent_of(store, n)?;
        }
        let started = number(
            &value,
            "attemptStartedAt",
            number(&value["run"], "startedAt", number(&value, "createdAt", 0.0)),
        );
        let last: Option<f64> = store.connection()?.query_row(
            "SELECT MAX(created_at) FROM messages WHERE sender=? AND kind<>'nudge'",
            [&node],
            |r| r.get(0),
        )?;
        let progress = number(&value["progress"], "lastChangeAt", 0.0)
            .max(started)
            .max(last.unwrap_or(0.0));
        let mut silent_since = started;
        if silent(&value)
            && let Some(dir) = value.pointer("/run/dir").and_then(Value::as_str)
        {
            for file in ["report.json", "session-status.json"] {
                if let Ok(bytes) = std::fs::read(std::path::Path::new(dir).join(file))
                    && let Ok(report) = serde_json::from_slice::<Value>(&bytes)
                    && matches!(text(&report, "status"), "needs-input" | "turn-ended")
                    && let Some(at) = report["at"].as_f64()
                {
                    silent_since = at;
                    break;
                }
            }
        }
        let planner = text(&value, "kind") == "orchestrate"
            && tables.contains("workflow_runs")
            && store.connection()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE orchestrator_task_id=?)",
                [id],
                |r| r.get::<_, bool>(0),
            )?;
        let awaiting=planner && ["workflow_questions","workflow_wakeups"].iter().all(|t|tables.contains(*t)) && store.connection()?.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions q WHERE q.asker_task_id=? AND q.asker_kind='orchestrator' AND (q.status='open' OR q.status='answered' AND EXISTS(SELECT 1 FROM workflow_wakeups w WHERE w.cause='question' AND w.ref=q.id AND w.done_at IS NULL AND w.turn_id IS NULL)))",[id],|r|r.get::<_,bool>(0))?;
        let held = awaiting
            || text(&value, "kind") != "orchestrate"
                && (text(&value, "interactionMode") == "conversation"
                    || value["interactive"] == true)
                && parent.as_deref() == Some("human");
        tasks.push(Task {
            work: messages::is_work(store, id)?,
            value,
            node,
            parent,
            depth,
            progress,
            silent_since,
            held,
            planner,
        });
    }
    let mut ids = |sql: &str| -> Result<Vec<String>> {
        Ok(store
            .connection()?
            .prepare(sql)?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let unread_ids =
        ids("SELECT id FROM messages WHERE status IN ('pending','delivered') ORDER BY id")?;
    let question_ids = ids(
        "SELECT id FROM messages q WHERE kind='question' AND status<>'held' AND NOT EXISTS (SELECT 1 FROM messages a WHERE a.reply_to=q.id AND a.kind='answer') AND NOT (status='delivered' AND sender NOT LIKE 'task:%' AND EXISTS(SELECT 1 FROM messages r WHERE r.sender=q.recipient AND r.recipient=q.sender AND r.kind='report' AND r.created_at>=q.delivered_at)) ORDER BY id",
    )?;
    let mut unread = Vec::new();
    let mut questions = Vec::new();
    for id in unread_ids {
        if let Some(m) = messages::get(store, &id)? {
            unread.push(m);
        }
    }
    for id in question_ids {
        if let Some(m) = messages::get(store, &id)?
            && number(&m, "createdAt", 0.0) >= ctx.now - 7.0 * 86400.0
        {
            questions.push(m);
        }
    }
    let strategy = load_strategy(&ctx.pacer_home).unwrap_or(Value::Null);
    let config = crate::policy::effective(&mut crate::policy::Store::new(&ctx.pacer_home), None)?;
    let idle_after_s = number(&strategy["execution"], "idle_after_min", 10.0) * 60.0;
    Ok(Snapshot {
        tasks,
        pending_live_answers,
        unread,
        questions,
        no_progress_s: number(
            &strategy["execution"],
            "no_progress_min",
            (idle_after_s + 60.0).max(1800.0) / 60.0,
        ) * 60.0,
        idle_after_s,
        retry_delivery: config["config"]["liveness"]["retry_delivery"] == true,
    })
}

pub fn analyze(s: &Snapshot, now: f64) -> Vec<Stall> {
    let open: BTreeMap<&str, &Task> = s
        .tasks
        .iter()
        .filter(|n| !is_closed(&n.value) && !truthy(n.value.get("archived")))
        .map(|n| (n.node.as_str(), n))
        .collect();
    let known = |p: &str| open.contains_key(p) || p == "human" || p.starts_with("external:");
    let is_active = |p: &str| open.get(p).is_some_and(|n| active(&n.value));
    let waiting = |m: &&Value| {
        open.get(text(m, "to"))
            .is_some_and(|n| !n.planner && waits(&n.value, m))
    };
    let unread: Vec<_> = s
        .unread
        .iter()
        .filter(|m| {
            known(text(m, "from"))
                && known(text(m, "to"))
                && !(text(m, "to").starts_with("task:")
                    && text(m, "status") == "delivered"
                    && !is_active(text(m, "to")))
                && !waiting(m)
        })
        .collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut into: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut edge = |a: &str, b: &str| {
        if a != b && known(a) && known(b) {
            out.entry(a.into()).or_default().insert(b.into());
            into.entry(b.into()).or_default().insert(a.into());
        }
    };
    for m in &unread {
        if !is_active(text(m, "from")) {
            edge(text(m, "from"), text(m, "to"));
        }
    }
    for q in &s.questions {
        if is_active(text(q, "from")) || waiting(&q) {
            continue;
        }
        if !text(q, "from").starts_with("task:")
            && text(q, "status") == "delivered"
            && open.get(text(q, "to")).is_some_and(|n| {
                text(&n.value, "state") == "needs_input" && open_question(&n.value)
            })
        {
            continue;
        }
        if open
            .get(text(q, "from"))
            .is_some_and(|n| text(&n.value, "state") == "needs_input")
            || matches!(text(q, "status"), "pending" | "delivered")
        {
            edge(text(q, "from"), text(q, "to"));
        }
    }
    for (p, n) in &open {
        if text(&n.value, "state") == "needs_input"
            && open_question(&n.value)
            && let Some(parent) = &n.parent
        {
            edge(p, parent);
        }
    }
    let blocking = |p: &str| {
        into.get(p)
            .map(|b| b.iter().cloned().collect())
            .unwrap_or_default()
    };
    let mut stalls: BTreeMap<String, Stall> = BTreeMap::new();
    for (p, n) in &open {
        let t = &n.value;
        let phase = text(&t["progress"], "phase");
        let reason = if !n.held && text(t, "state") == "running" && phase == "idle" {
            Some("idle_run")
        } else if !n.held
            && silent(t)
            && !open_question(t)
            && !s.questions.iter().any(|q| text(q, "from") == *p)
        {
            (now - n.silent_since >= s.idle_after_s).then_some("silent_prompt")
        } else if !n.held
            && text(t, "state") == "running"
            && t["progress"]["gitObserved"] == true
            && !truthy(t.pointer("/progress/controlled"))
            && !["idle", "needs-input", "driving", "testing"].contains(&phase)
            && !matches!(text(&t["conversation"], "activity"), "idle" | "waiting")
            && now - n.progress >= s.no_progress_s
        {
            Some("no_progress")
        } else if (n.planner || !active(t) && (!n.work || s.retry_delivery))
            && unread.iter().any(|m| {
                text(m, "to") == *p
                    && text(m, "status") == "pending"
                    && !s.pending_live_answers.contains(text(m, "id"))
            })
        {
            Some("undelivered")
        } else {
            None
        };
        if let Some(r) = reason {
            stalls.insert((*p).into(), Stall::new(p, r, blocking(p)));
        }
    }
    for p in unread
        .iter()
        .map(|m| text(m, "to"))
        .chain(into.keys().map(String::as_str))
        .filter(|p| !p.starts_with("task:"))
    {
        stalls.insert(
            p.into(),
            Stall::new(
                p,
                if p == "human" {
                    "unread_human"
                } else {
                    "unread_external"
                },
                blocking(p),
            ),
        );
    }
    for component in cycles(&out) {
        let members: BTreeSet<_> = component.into_iter().collect();
        let deepest = members
            .iter()
            .filter_map(|p| open.get(p.as_str()).map(|n| (p, n.depth)))
            .max_by(|(a, da), (b, db)| da.cmp(db).then_with(|| b.cmp(a)))
            .map(|(p, _)| p.clone());
        for p in &members {
            let mut stall = Stall::new(p, "cycle", blocking(p));
            stall.deepest = deepest.clone();
            stall.waiting_on = out
                .get(p)
                .and_then(|s| s.iter().find(|q| members.contains(*q)))
                .cloned();
            stalls.insert(p.clone(), stall);
        }
    }
    for (p, n) in &open {
        if !owes_decision(&n.value) {
            continue;
        }
        let Some(caller) = n.parent.as_deref().filter(|p| !p.starts_with("task:")) else {
            continue;
        };
        if unread
            .iter()
            .any(|m| text(m, "from") == caller && text(m, "to") == *p)
            || stalls.get(caller).is_some_and(|s| s.reason == "cycle")
        {
            continue;
        }
        let mut b = stalls
            .get(caller)
            .map(|s| s.blocking.clone())
            .unwrap_or_default();
        b.push((*p).into());
        b.sort();
        b.dedup();
        stalls.insert(caller.into(), Stall::new(caller, "caller_decision", b));
    }
    stalls.into_values().collect()
}

/// Iterative Kosaraju: linear graph traversal without recursion on persisted participant rows.
fn cycles(out: &BTreeMap<String, BTreeSet<String>>) -> Vec<Vec<String>> {
    let mut reverse: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (from, targets) in out {
        for to in targets {
            reverse.entry(to.clone()).or_default().push(from.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    for root in out.keys() {
        let mut todo = vec![(root.clone(), false)];
        while let Some((node, exit)) = todo.pop() {
            if exit {
                order.push(node);
                continue;
            }
            if !seen.insert(node.clone()) {
                continue;
            }
            todo.push((node.clone(), true));
            if let Some(targets) = out.get(&node) {
                todo.extend(targets.iter().rev().cloned().map(|n| (n, false)));
            }
        }
    }
    let mut assigned = BTreeSet::new();
    let mut found = Vec::new();
    for root in order.into_iter().rev() {
        if assigned.contains(&root) {
            continue;
        }
        let mut group = Vec::new();
        let mut todo = vec![root];
        while let Some(node) = todo.pop() {
            if !assigned.insert(node.clone()) {
                continue;
            }
            if let Some(next) = reverse.get(&node) {
                todo.extend(next.iter().cloned());
            }
            group.push(node);
        }
        if group.len() > 1 {
            group.sort();
            found.push(group);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycles_keep_one_way_bridges_and_singletons_out() {
        let out = BTreeMap::from([
            ("a".into(), BTreeSet::from(["b".into()])),
            ("b".into(), BTreeSet::from(["a".into(), "c".into()])),
            ("c".into(), BTreeSet::from(["d".into()])),
            ("d".into(), BTreeSet::from(["c".into(), "e".into()])),
        ]);
        let mut found = cycles(&out);
        found.sort();
        assert_eq!(found, vec![vec!["a", "b"], vec!["c", "d"]]);
    }
}
