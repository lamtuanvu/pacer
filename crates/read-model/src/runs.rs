//! Live `runs` summaries for the /v3 snapshot. Read-only over workflow tables.
use crate::js::*;
use pacer_foundation::Ctx;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

fn has_table(db: &Connection, name: &str) -> bool {
    db.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
        [name],
        |_| Ok(true),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(false)
}

fn open_ro(ctx: &Ctx) -> Option<Connection> {
    let path = ctx.pacer_home.join("state/tasks.db");
    Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

/// Bijective base-26 letters: A–Z, AA, AB, … (matches `src/workflow/letters.ts`).
pub fn letter_at(index: u32) -> String {
    let mut i = index as i64;
    let mut out = String::new();
    loop {
        let rem = (i % 26) as u8;
        out.insert(0, char::from(b'A' + rem));
        i = i / 26 - 1;
        if i < 0 {
            break;
        }
    }
    out
}

pub fn next_letter(used: &HashSet<String>) -> String {
    let mut i = 0u32;
    loop {
        let letter = letter_at(i);
        if !used.contains(&letter) {
            return letter;
        }
        i += 1;
    }
}

pub fn resolve_run_letters(runs: &[(String, f64, Option<String>)]) -> HashMap<String, String> {
    let mut used = HashSet::new();
    let mut out = HashMap::new();
    for (id, _, letter) in runs {
        if let Some(l) = letter {
            let t = l.trim().to_uppercase();
            if !t.is_empty() {
                out.insert(id.clone(), t.clone());
                used.insert(t);
            }
        }
    }
    let mut missing: Vec<_> = runs
        .iter()
        .filter(|(id, _, _)| !out.contains_key(id))
        .map(|(id, at, _)| (id.clone(), *at))
        .collect();
    missing.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    for (id, _) in missing {
        let letter = next_letter(&used);
        used.insert(letter.clone());
        out.insert(id, letter);
    }
    out
}

fn priority_rank(p: &str) -> i32 {
    match p {
        "urgent" => 0,
        "background" => 2,
        _ => 1,
    }
}

fn unblocks_rank(blocks: &str) -> i32 {
    match blocks {
        "run" | "step" => 0,
        "branch" => 1,
        _ => 2,
    }
}

fn as_priority(p: &str) -> &'static str {
    match p {
        "urgent" => "urgent",
        "background" => "background",
        _ => "normal",
    }
}

fn engine_owned(kind: &str) -> bool {
    kind == "orchestrate" || kind == "workflow-root"
}

/// Fields the waits_on actionable-failure rule reads (TS `failedBranchActions`).
#[derive(Clone)]
struct StepFact {
    step_id: String,
    attempt: i64,
    branch: String,
    task_id: Option<String>,
    status: String,
    advanced_at: Option<f64>,
    trigger: Option<String>,
    /// `result.childRunId` when present (choose_workflow stamp).
    child_run_id: Option<String>,
}

const MAX_STEP_RETRIES: i64 = 3;

fn fanout_attempt(row: &StepFact) -> i64 {
    if let Some(trigger) = row.trigger.as_deref()
        && let Some(rest) = trigger.strip_prefix("retry:")
        && let Some((n, _)) = rest.split_once(':')
        && let Ok(v) = n.parse::<i64>()
    {
        return v;
    }
    row.attempt
}

fn fanout_joined(rows: &[StepFact], row: &StepFact) -> bool {
    let attempt = fanout_attempt(row);
    rows.iter()
        .any(|j| j.branch.is_empty() && j.step_id == row.step_id && fanout_attempt(j) == attempt)
}

fn real_retries_spent(rows: &[StepFact], failed: &StepFact) -> i64 {
    let visit = if failed.branch.is_empty() {
        None
    } else {
        Some(fanout_attempt(failed))
    };
    rows.iter()
        .filter(|s| {
            if s.step_id != failed.step_id || s.branch != failed.branch {
                return false;
            }
            if s.status != "failed" || s.advanced_at.is_none() {
                return false;
            }
            if let Some(v) = visit
                && fanout_attempt(s) != v
            {
                return false;
            }
            rows.iter().any(|later| {
                later.step_id == s.step_id
                    && later.branch == s.branch
                    && later.attempt > s.attempt
                    && match visit {
                        Some(v) => fanout_attempt(later) == v,
                        None => true,
                    }
            })
        })
        .count() as i64
}

fn child_run_id_from_result(result: &Option<String>) -> Option<String> {
    let raw = result.as_deref()?;
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    v.get("childRunId")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

fn approved_tip_from_reason(reason: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?i)\btip=([0-9a-f]{40,64})\b").ok()?;
    re.captures(reason)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

/// Decisions for one run: (kind, actor, reason), oldest first.
fn run_decisions(db: &Connection, run_id: &str) -> Vec<(String, String, String)> {
    if !has_table(db, "workflow_decisions") {
        return Vec::new();
    }
    let Ok(mut stmt) = db.prepare(
        "SELECT kind, actor, reason FROM workflow_decisions WHERE run_id = ? ORDER BY at, rowid",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([run_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn approval_answered(decisions: &[(String, String, String)], at: usize) -> bool {
    let tip = approved_tip_from_reason(&decisions[at].2);
    decisions.iter().enumerate().any(|(i, (kind, _, reason))| {
        kind == "published"
            && (i > at
                || tip
                    .as_ref()
                    .is_some_and(|t| approved_tip_from_reason(reason).as_ref() == Some(t)))
    })
}

/// Whether this run itself owes a person publish approval (TS `unpublishedApproval`).
fn run_owes_publish(db: &Connection, run_id: &str) -> bool {
    let decisions = run_decisions(db, run_id);
    let mut at = decisions.len() as i64 - 1;
    while at >= 0 {
        let (kind, actor, _) = &decisions[at as usize];
        if kind == "publish_approved" && actor == "person" {
            break;
        }
        at -= 1;
    }
    if at < 0 {
        return false;
    }
    !approval_answered(&decisions, at as usize)
}

/// Whether a person approval on this run was answered by a publication (TS `hasApprovedPublication`).
fn has_approved_publication(db: &Connection, run_id: &str) -> bool {
    let decisions = run_decisions(db, run_id);
    decisions.iter().enumerate().any(|(i, (kind, actor, _))| {
        kind == "publish_approved" && actor == "person" && approval_answered(&decisions, i)
    })
}

/// Chosen child run ids for one run, oldest attempt first per choose step.
fn chosen_by_step(
    db: &Connection,
    run_id: &str,
    all_steps: &HashMap<String, Vec<StepFact>>,
) -> HashMap<String, Vec<String>> {
    let mut by_step: HashMap<String, Vec<(i64, String)>> = HashMap::new();
    if let Some(steps) = all_steps.get(run_id) {
        for s in steps {
            if let Some(child) = &s.child_run_id {
                by_step
                    .entry(s.step_id.clone())
                    .or_default()
                    .push((s.attempt, child.clone()));
            }
        }
    } else if has_table(db, "workflow_steps")
        && let Ok(mut stmt) = db.prepare(
            "SELECT step_id, attempt, result FROM workflow_steps WHERE run_id = ? ORDER BY attempt",
        )
        && let Ok(rows) = stmt.query_map([run_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
    {
        for (step_id, attempt, result) in rows.flatten() {
            if let Some(child) = child_run_id_from_result(&result) {
                by_step.entry(step_id).or_default().push((attempt, child));
            }
        }
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for (step_id, mut chosen) in by_step {
        chosen.sort_by_key(|(attempt, _)| *attempt);
        let mut ids = Vec::new();
        for (_, id) in chosen {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        out.insert(step_id, ids);
    }
    out
}

fn parent_run_id(db: &Connection, run_id: &str) -> Option<String> {
    if !has_table(db, "workflow_runs") {
        return None;
    }
    db.query_row(
        "SELECT parent_run_id FROM workflow_runs WHERE id = ?",
        [run_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

/// Whether `child` is still owned by its parent under this choose step (TS `ownedOfStep`).
fn child_still_owned(
    db: &Connection,
    chosen: &[String],
    index: usize,
    all_steps: &HashMap<String, Vec<StepFact>>,
    owe_cache: &mut HashMap<String, bool>,
) -> bool {
    if index + 1 >= chosen.len() {
        return true;
    }
    !chosen[index + 1..]
        .iter()
        .any(|later| satisfied(db, later, all_steps, owe_cache))
}

/// Owned children of `run_id` that still belong to its tree (TS `ownedChildren`).
fn owned_children(
    db: &Connection,
    run_id: &str,
    all_steps: &HashMap<String, Vec<StepFact>>,
    owe_cache: &mut HashMap<String, bool>,
) -> Vec<String> {
    let mut out = Vec::new();
    for chosen in chosen_by_step(db, run_id, all_steps).into_values() {
        for (i, id) in chosen.iter().enumerate() {
            if parent_run_id(db, id).as_deref() != Some(run_id) {
                continue;
            }
            if child_still_owned(db, &chosen, i, all_steps, owe_cache) {
                out.push(id.clone());
            }
        }
    }
    out
}

/// A replacement discharges a superseded child's debt (TS `satisfied`).
fn satisfied(
    db: &Connection,
    run_id: &str,
    all_steps: &HashMap<String, Vec<StepFact>>,
    owe_cache: &mut HashMap<String, bool>,
) -> bool {
    if unpublished_in_tree(db, run_id, all_steps, owe_cache) {
        return false;
    }
    owned_tree(db, run_id, all_steps, owe_cache)
        .into_iter()
        .any(|id| has_approved_publication(db, &id))
}

/// This run and its owned choose descendants (TS `ownedTree`).
fn owned_tree(
    db: &Connection,
    run_id: &str,
    all_steps: &HashMap<String, Vec<StepFact>>,
    owe_cache: &mut HashMap<String, bool>,
) -> Vec<String> {
    let mut out = vec![run_id.to_string()];
    for id in owned_children(db, run_id, all_steps, owe_cache) {
        out.extend(owned_tree(db, &id, all_steps, owe_cache));
    }
    out
}

/// Owned choose descendants of `run_id` (latest child per choose step, plus
/// superseded ones not yet satisfied). Matches TS `unpublishedApprovalInTree`.
fn unpublished_in_tree(
    db: &Connection,
    run_id: &str,
    all_steps: &HashMap<String, Vec<StepFact>>,
    cache: &mut HashMap<String, bool>,
) -> bool {
    if let Some(hit) = cache.get(run_id) {
        return *hit;
    }
    if run_owes_publish(db, run_id) {
        cache.insert(run_id.to_string(), true);
        return true;
    }
    for child_id in owned_children(db, run_id, all_steps, cache) {
        if unpublished_in_tree(db, &child_id, all_steps, cache) {
            cache.insert(run_id.to_string(), true);
            return true;
        }
    }
    cache.insert(run_id.to_string(), false);
    false
}

/// True when retry or skip is still open (TS `isActionableFailedStep` / `failedBranchActions`).
fn is_actionable_failed(
    rows: &[StepFact],
    row: &StepFact,
    child_owes_publish: &HashSet<String>,
) -> bool {
    if row.status != "failed" {
        return false;
    }
    if rows
        .iter()
        .any(|s| s.step_id == row.step_id && s.branch == row.branch && s.attempt > row.attempt)
    {
        return false;
    }
    // Fan-out only: advanced_at without a successor means dismissed or join-closed.
    if !row.branch.is_empty() && row.advanced_at.is_some() {
        return false;
    }
    if !row.branch.is_empty() && fanout_joined(rows, row) {
        return false;
    }
    let retry = real_retries_spent(rows, row) < MAX_STEP_RETRIES;
    let skip_blocked = row
        .child_run_id
        .as_ref()
        .is_some_and(|id| child_owes_publish.contains(id));
    let skip = !skip_blocked;
    retry || skip
}

/// Compose live run summaries. Missing workflow tables → [].
#[allow(clippy::collapsible_if, clippy::type_complexity)]
pub fn snapshot_runs(ctx: &Ctx) -> Vec<Value> {
    let db = match open_ro(ctx) {
        Some(db) => db,
        None => return Vec::new(),
    };
    if !has_table(&db, "workflow_runs") {
        return Vec::new();
    }

    let run_cols: HashSet<String> = db
        .prepare("PRAGMA table_info(workflow_runs)")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |row| row.get::<_, String>(1))
                .ok()
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();
    let col_bare = |name: &str, fallback: &str| {
        if run_cols.contains(name) {
            name.to_string()
        } else {
            fallback.to_string()
        }
    };
    let sql = format!(
        "SELECT id, title, workflow, status, {priority}, {paused}, {letter}, created_at,
                {orch_state}, {planner}, {pending}, reason, {next_wake}, {origin}, {session_id}
         FROM workflow_runs
         WHERE status IN ('running', 'waiting')
         ORDER BY created_at, id",
        priority = col_bare("priority", "NULL"),
        paused = col_bare("paused_reason", "NULL"),
        letter = col_bare("letter", "NULL"),
        orch_state = col_bare("orchestrator_state", "NULL"),
        planner = col_bare("planner", "NULL"),
        pending = col_bare("pending_planner", "NULL"),
        next_wake = col_bare("next_wake_at", "NULL"),
        origin = col_bare("origin", "NULL"),
        session_id = col_bare("session_id", "NULL"),
    );
    let mut run_stmt = match db.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    type RunTuple = (
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        f64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<f64>,
        Option<String>,
        Option<String>,
    );

    let run_rows: Vec<RunTuple> = match run_stmt.query_map([], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
            row.get(7)?,
            row.get(8)?,
            row.get(9)?,
            row.get(10)?,
            row.get(11)?,
            row.get(12)?,
            row.get(13)?,
            row.get(14)?,
        ))
    }) {
        Ok(rows) => rows.flatten().collect(),
        Err(_) => return Vec::new(),
    };

    let letter_inputs: Vec<_> = run_rows
        .iter()
        .map(|(id, _, _, _, _, _, letter, at, ..)| (id.clone(), *at, letter.clone()))
        .collect();
    let letters = resolve_run_letters(&letter_inputs);

    // One query: all steps for live runs (advanced_at/trigger optional on older schemas).
    let step_cols: HashSet<String> = if has_table(&db, "workflow_steps") {
        db.prepare("PRAGMA table_info(workflow_steps)")
            .ok()
            .and_then(|mut s| {
                s.query_map([], |row| row.get::<_, String>(1))
                    .ok()
                    .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default()
    } else {
        HashSet::new()
    };
    let advanced_expr = if step_cols.contains("advanced_at") {
        "s.advanced_at"
    } else {
        "NULL"
    };
    let trigger_expr = if step_cols.contains("trigger") {
        "s.\"trigger\""
    } else {
        "NULL"
    };
    let result_expr = if step_cols.contains("result") {
        "s.result"
    } else {
        "NULL"
    };
    let mut steps_by_run: HashMap<String, Vec<StepFact>> = HashMap::new();
    if has_table(&db, "workflow_steps") {
        let sql = format!(
            "SELECT s.run_id, s.step_id, s.attempt, s.branch, s.task_id, s.status, {advanced_expr}, {trigger_expr}, {result_expr}
             FROM workflow_steps s
             JOIN workflow_runs r ON r.id = s.run_id
             WHERE r.status IN ('running', 'waiting')"
        );
        let mut step_stmt = match db.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        if let Ok(rows) = step_stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<f64>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        }) {
            for row in rows.flatten() {
                let (
                    run_id,
                    step_id,
                    attempt,
                    branch,
                    task_id,
                    status,
                    advanced_at,
                    trigger,
                    result,
                ) = row;
                let child_run_id = child_run_id_from_result(&result);
                steps_by_run.entry(run_id).or_default().push(StepFact {
                    step_id,
                    attempt,
                    branch: branch.unwrap_or_default(),
                    task_id,
                    status,
                    advanced_at,
                    trigger,
                    child_run_id,
                });
            }
        }
    }

    // Choose children whose tree still owes a publication (TS chooseSkipBlockedByPublish).
    let mut child_owes_publish: HashSet<String> = HashSet::new();
    {
        let mut cache: HashMap<String, bool> = HashMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        for steps in steps_by_run.values() {
            for step in steps {
                if step.status != "failed" {
                    continue;
                }
                let Some(child_id) = &step.child_run_id else {
                    continue;
                };
                if !seen.insert(child_id.clone()) {
                    continue;
                }
                if unpublished_in_tree(&db, child_id, &steps_by_run, &mut cache) {
                    child_owes_publish.insert(child_id.clone());
                }
            }
        }
    }

    // Task kinds for engine-owned exclusion (one query).
    let mut task_kinds: HashMap<String, String> = HashMap::new();
    if has_table(&db, "tasks") {
        let mut ids = HashSet::new();
        for steps in steps_by_run.values() {
            for step in steps {
                if let Some(id) = &step.task_id {
                    ids.insert(id.clone());
                }
            }
        }
        if !ids.is_empty() {
            // Restrict to referenced task ids (chunked); never scan the whole tasks table.
            let id_list: Vec<String> = ids.into_iter().collect();
            const CHUNK: usize = 400;
            for chunk in id_list.chunks(CHUNK) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let sql = format!(
                    "SELECT id, COALESCE(json_extract(record, '$.kind'), '') FROM tasks WHERE id IN ({placeholders})"
                );
                let mut stmt = match db.prepare(&sql) {
                    Ok(s) => s,
                    Err(_) => return Vec::new(),
                };
                let params: Vec<&dyn rusqlite::types::ToSql> = chunk
                    .iter()
                    .map(|id| id as &dyn rusqlite::types::ToSql)
                    .collect();
                if let Ok(rows) = stmt.query_map(params.as_slice(), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                }) {
                    for (tid, kind) in rows.flatten() {
                        task_kinds.insert(tid, kind);
                    }
                }
            }
        }
    }

    // Open person questions (blocks) and orchestrator questions — one query each.
    let mut person_blocks: HashMap<String, Vec<String>> = HashMap::new();
    let mut orch_asks: HashSet<String> = HashSet::new();
    if has_table(&db, "workflow_questions") {
        if let Ok(mut stmt) = db.prepare(
            "SELECT run_id, blocks FROM workflow_questions
             WHERE status = 'open' AND answerer = 'person'",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                for (run_id, blocks) in rows.flatten() {
                    person_blocks.entry(run_id).or_default().push(blocks);
                }
            }
        }
        if let Ok(mut stmt) = db.prepare(
            "SELECT DISTINCT run_id FROM workflow_questions
             WHERE status = 'open' AND answerer = 'orchestrator'",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
                for id in rows.flatten() {
                    orch_asks.insert(id);
                }
            }
        }
    }

    let mut composed = Vec::new();
    for row in &run_rows {
        let (
            id,
            title,
            workflow,
            status,
            priority,
            paused_reason,
            _letter,
            created_at,
            orch_state,
            planner,
            pending_planner,
            reason,
            next_wake_at,
            origin,
            session_id,
        ) = row;

        let steps = steps_by_run.get(id).cloned().unwrap_or_default();
        // Latest attempt per (step_id, branch).
        let mut latest: HashMap<(String, String), StepFact> = HashMap::new();
        for step in &steps {
            let key = (step.step_id.clone(), step.branch.clone());
            let replace = match latest.get(&key) {
                None => true,
                Some(prev) => step.attempt >= prev.attempt,
            };
            if replace {
                latest.insert(key, step.clone());
            }
        }

        let mut counts = json!({"running":0,"waiting":0,"done":0,"failed":0});
        let mut waiting_no_task = false;
        let mut executor_work = false;
        for step in latest.values() {
            if let Some(tid) = &step.task_id {
                if task_kinds
                    .get(tid)
                    .map(|k| engine_owned(k))
                    .unwrap_or(false)
                {
                    continue;
                }
            }
            match step.status.as_str() {
                "running" => {
                    counts["running"] = json!(counts["running"].as_i64().unwrap_or(0) + 1);
                    if step.task_id.is_some() {
                        executor_work = true;
                    }
                }
                "waiting" => {
                    counts["waiting"] = json!(counts["waiting"].as_i64().unwrap_or(0) + 1);
                    // A generate step waiting on its child run is executor work while steps of that run are running.
                    let child_works = step.child_run_id.as_ref().is_some_and(|child| {
                        steps_by_run
                            .get(child)
                            .is_some_and(|rows| rows.iter().any(|r| r.status == "running"))
                    });
                    if child_works {
                        executor_work = true;
                    } else if step.task_id.is_none() {
                        waiting_no_task = true;
                    } else {
                        executor_work = true;
                    }
                }
                "done" => counts["done"] = json!(counts["done"].as_i64().unwrap_or(0) + 1),
                "failed" => counts["failed"] = json!(counts["failed"].as_i64().unwrap_or(0) + 1),
                _ => {}
            }
        }

        let open_person = person_blocks.contains_key(id);
        let orch = orch_state.as_deref().unwrap_or("");
        let failed_for_you = !matches!(status.as_str(), "done" | "failed" | "stopped")
            && latest
                .values()
                .any(|step| is_actionable_failed(&steps, step, &child_owes_publish));
        let waits_on = if open_person {
            "you"
        } else if orch_asks.contains(id)
            || orch == "turn"
            || orch == "retrying"
            || orch == "blocked"
            || waiting_no_task
        {
            "planner"
        } else if failed_for_you {
            // A failed step the planner left for the person (retry/skip) waits on you (R4).
            "you"
        } else if executor_work {
            "executors"
        } else {
            "nothing"
        };

        let prio = as_priority(priority.as_deref().unwrap_or("normal"));
        let mut orchestrator = Map::new();
        orchestrator.insert(
            "state".into(),
            json!(if orch.is_empty() { "idle" } else { orch }),
        );
        let planner_val = pending_planner
            .as_ref()
            .filter(|s| !s.is_empty())
            .or_else(|| planner.as_ref().filter(|s| !s.is_empty()));
        if let Some(p) = planner_val {
            orchestrator.insert("planner".into(), json!(p));
        }
        if let Some(r) = reason.as_ref().filter(|s| !s.is_empty()) {
            orchestrator.insert("reason".into(), json!(r));
        }
        if let Some(n) = next_wake_at {
            orchestrator.insert("next_wake_at".into(), number(*n));
        }
        if let Some(sid) = session_id.as_ref().filter(|s| !s.is_empty()) {
            orchestrator.insert("session_id".into(), json!(sid));
        }

        let mut obj = Map::new();
        obj.insert("id".into(), json!(id));
        obj.insert(
            "letter".into(),
            json!(letters.get(id).cloned().unwrap_or_else(|| "A".into())),
        );
        obj.insert("title".into(), json!(title));
        obj.insert("workflow".into(), json!(workflow));
        if let Some(o) = origin.as_ref().filter(|s| !s.is_empty()) {
            obj.insert("origin".into(), json!(o));
        }
        obj.insert("status".into(), json!(status));
        obj.insert("priority".into(), json!(prio));
        if let Some(pr) = paused_reason.as_ref().filter(|s| !s.is_empty()) {
            obj.insert("paused_reason".into(), json!(pr));
        }
        obj.insert("waits_on".into(), json!(waits_on));
        obj.insert("steps".into(), counts);
        obj.insert("orchestrator".into(), Value::Object(orchestrator));

        let ub = person_blocks
            .get(id)
            .map(|bs| bs.iter().map(|b| unblocks_rank(b)).min().unwrap_or(2))
            .unwrap_or(2);
        composed.push((
            priority_rank(prio),
            ub,
            *created_at,
            id.clone(),
            Value::Object(obj),
        ));
    }

    composed.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.3.cmp(&b.3))
    });
    composed.into_iter().map(|(_, _, _, _, v)| v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letter_sequence() {
        assert_eq!(letter_at(0), "A");
        assert_eq!(letter_at(25), "Z");
        assert_eq!(letter_at(26), "AA");
        assert_eq!(letter_at(27), "AB");
        assert_eq!(letter_at(52), "BA");
    }
}
