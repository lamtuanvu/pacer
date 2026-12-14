//! Durable publication debt, including superseded choose-workflow children.
use crate::{
    model::{RunRow, StepKey},
    ports::Store,
};
use pacer_foundation::api::{Code, CoreError};
use pacer_workflow::{defs::internal, schema::StepDef};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub const TRIGGER: &str = "publish-hold:";
pub const PREFACE: &str = "Publishing did not happen, so this run cannot finish. Approve to publish again, or stop the run.";
#[derive(Clone, Debug)]
pub struct Decision {
    pub run: String,
    pub step: String,
    pub attempt: i64,
    pub actor: String,
    pub kind: String,
    pub reason: String,
    pub at: f64,
}
pub fn tip(reason: &str) -> Option<String> {
    regex::Regex::new(r"(?i-u:\btip=([0-9a-f]{40,64})\b)")
        .ok()?
        .captures(reason)?
        .get(1)
        .map(|s| s.as_str().to_ascii_lowercase())
}
pub fn decisions(db: &Connection, id: &str) -> Result<Vec<Decision>, CoreError> {
    let mut q = db.prepare("SELECT run_id,step_id,attempt,actor,kind,reason,at FROM workflow_decisions WHERE run_id=? ORDER BY at,rowid").map_err(internal)?;
    q.query_map([id], |r| {
        Ok(Decision {
            run: r.get(0)?,
            step: r.get(1)?,
            attempt: r.get(2)?,
            actor: r.get(3)?,
            kind: r.get(4)?,
            reason: r.get(5)?,
            at: r.get(6)?,
        })
    })
    .map_err(internal)?
    .collect::<Result<_, _>>()
    .map_err(internal)
}
fn person(d: &Decision) -> bool {
    d.kind == "publish_approved" && d.actor == "person"
}
fn answered(ds: &[Decision], index: usize) -> bool {
    let wanted = tip(&ds[index].reason);
    ds.iter().enumerate().any(|(i, d)| {
        d.kind == "published"
            && (i > index
                || wanted
                    .as_ref()
                    .is_some_and(|t| tip(&d.reason).as_ref() == Some(t)))
    })
}
pub fn unpaid(db: &Connection, id: &str) -> Result<Option<Decision>, CoreError> {
    let ds = decisions(db, id)?;
    Ok(ds
        .iter()
        .rposition(person)
        .filter(|i| !answered(&ds, *i))
        .map(|i| ds[i].clone()))
}
pub fn record(
    db: &Connection,
    key: &StepKey,
    actor: &str,
    kind: &str,
    choice: &str,
    reason: &str,
    now: f64,
) -> Result<(), CoreError> {
    db.execute("INSERT INTO workflow_decisions(id,run_id,step_id,attempt,actor,kind,choice,reason,at) VALUES (?,?,?,?,?,?,?,?,?)", params![format!("dec_{}",uuid::Uuid::new_v4().simple()),key.run_id,key.step_id,key.attempt,actor,kind,choice,reason,now]).map_err(internal)?;
    Ok(())
}
pub fn child(result: Option<&Value>) -> Option<&str> {
    result?
        .get("childRunId")?
        .as_str()
        .filter(|s| !s.is_empty())
}

fn chosen<S: Store>(db: &Connection, id: &str) -> Result<BTreeMap<String, Vec<String>>, CoreError> {
    let run = S::require_run(db, id)?;
    let Some(def) = S::load_def(db, &run)? else {
        return Ok(BTreeMap::new());
    };
    let mut rows = S::steps_of_run(db, id)?;
    rows.sort_by_key(|r| r.key.attempt);
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        if matches!(
            def.steps.get(&row.key.step_id),
            Some(StepDef::ChooseWorkflow(_))
        ) && let Some(id) = child(row.result.as_ref())
        {
            let children = out.entry(row.key.step_id).or_default();
            if !children.iter().any(|c| c == id) {
                children.push(id.to_owned());
            }
        }
    }
    Ok(out)
}
/// Returns unpaid debt and whether this owned tree has an answered person approval.
fn tree<S: Store>(
    db: &Connection,
    id: &str,
    seen: &mut HashSet<String>,
) -> Result<(Option<Decision>, bool), CoreError> {
    if !seen.insert(id.to_owned()) {
        return Err(internal("publish hold run cycle"));
    }
    let mut debt = unpaid(db, id)?;
    let ds = decisions(db, id)?;
    let mut published = ds
        .iter()
        .enumerate()
        .any(|(i, d)| person(d) && answered(&ds, i));
    for children in chosen::<S>(db, id)?.values() {
        let mut later_satisfied = false;
        for child in children.iter().rev() {
            if S::require_run(db, child)?.parent_run_id.as_deref() != Some(id) {
                continue;
            }
            let (child_debt, child_published) = tree::<S>(db, child, seen)?;
            if !later_satisfied {
                if debt.is_none() {
                    debt = child_debt.clone();
                }
                published |= child_published;
            }
            later_satisfied |= child_debt.is_none() && child_published;
        }
    }
    seen.remove(id);
    Ok((debt, published))
}
pub fn unpaid_tree<S: Store>(db: &Connection, id: &str) -> Result<Option<Decision>, CoreError> {
    tree::<S>(db, id, &mut HashSet::new()).map(|(d, _)| d)
}
pub fn guard_done<S: Store>(db: &Connection, id: &str) -> Result<(), CoreError> {
    if unpaid_tree::<S>(db, id)?.is_some() {
        return Err(CoreError::new(
            Code::NotAllowed,
            format!("run {id} was approved for publishing and has not been published"),
        ));
    }
    Ok(())
}
pub fn guard_skip<S: Store>(db: &Connection, result: Option<&Value>) -> Result<(), CoreError> {
    if let Some(id) = child(result) {
        guard_done::<S>(db, id)?;
    }
    Ok(())
}

/// The finish backstop runs in the engine's existing immediate transaction.
/// Returns the status to write (done, waiting, or failed).
pub fn finish<S: Store>(
    db: &Connection,
    run: &RunRow,
    now: f64,
) -> Result<&'static str, CoreError> {
    let Some(approval) = unpaid_tree::<S>(db, &run.id)? else {
        return Ok("done");
    };
    let Some(def) = S::load_def(db, run)? else {
        return Ok("failed");
    };
    let Some(StepDef::Human(human)) = def.steps.get(&approval.step) else {
        return Ok("failed");
    };
    if approval.run != run.id {
        return Ok("failed");
    }
    let rows = S::steps_of_run(db, &run.id)?;
    let prior = rows
        .iter()
        .filter(|r| r.key.step_id == approval.step)
        .collect::<Vec<_>>();
    if prior.iter().any(|r| r.status == "waiting") {
        return Ok("waiting");
    }
    let attempt = prior.iter().map(|r| r.key.attempt).max().unwrap_or(0) + 1;
    let trigger = format!("{TRIGGER}{}/{}#{attempt}", run.id, approval.step);
    db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,\"trigger\") VALUES (?,?,?,'','waiting',?,?)",params![run.id,approval.step,attempt,now,trigger]).map_err(internal)?;
    let options = human
        .question
        .options
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| json!(v.iter().map(|s| json!({"value":s})).collect::<Vec<_>>()).to_string());
    let kind = serde_json::to_value(human.question.kind).map_err(internal)?;
    let id = new_id("q_");
    db.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,asker_kind,text,answer_type,options,blocks,answerer,chain,status,rev,created_at) VALUES (?,?,?,?,'human_step',?,?,?,'step','person','[]','open',1,?)",params![id,run.id,approval.step,attempt,format!("{PREFACE} {}",human.question.text),kind.as_str().unwrap_or("text"),options,now]).map_err(internal)?;
    Ok("waiting")
}

fn owned_children<S: Store>(db: &Connection, id: &str) -> Result<Vec<(String, String)>, CoreError> {
    let mut out = vec![];
    for (step, children) in chosen::<S>(db, id)? {
        let mut satisfied = false;
        for child in children.into_iter().rev() {
            if !satisfied && S::require_run(db, &child)?.parent_run_id.as_deref() == Some(id) {
                out.push((step.clone(), child.clone()));
            }
            let (debt, published) = tree::<S>(db, &child, &mut HashSet::new())?;
            satisfied |= debt.is_none() && published;
        }
    }
    Ok(out)
}
fn failed<S: Store>(db: &Connection, id: &str) -> Result<Vec<crate::model::StepRow>, CoreError> {
    let rows = S::steps_of_run(db, id)?;
    Ok(rows
        .iter()
        .filter(|r| {
            r.status == "failed"
                && !rows.iter().any(|later| {
                    later.key.step_id == r.key.step_id
                        && later.key.branch == r.key.branch
                        && later.key.attempt > r.key.attempt
                })
        })
        .cloned()
        .collect())
}
fn busy<S: Store>(
    db: &Connection,
    run: &RunRow,
    seen: &mut HashSet<String>,
) -> Result<bool, CoreError> {
    if !seen.insert(run.id.clone()) {
        return Err(internal("publish busy run cycle"));
    }
    let def = S::load_def(db, run)?;
    let rows = S::steps_of_run(db, &run.id)?;
    let open = rows
        .iter()
        .filter(|r| matches!(r.status.as_str(), "running" | "waiting"))
        .collect::<Vec<_>>();
    for row in &open {
        let kind = def.as_ref().and_then(|d| d.steps.get(&row.key.step_id));
        if !matches!(
            kind,
            Some(StepDef::ChooseWorkflow(_) | StepDef::Generate(_))
        ) {
            return Ok(true);
        }
        let Some(child) = child(row.result.as_ref()) else {
            return Ok(true);
        };
        let child = S::require_run(db, child)?;
        if child.is_terminal() {
            return Ok(true);
        }
        if matches!(kind, Some(StepDef::Generate(_)))
            && (busy::<S>(db, &child, seen)?
                || S::steps_of_run(db, &child.id)?
                    .iter()
                    .any(|r| r.status == "failed" && r.advanced_at.is_none()))
        {
            return Ok(true);
        }
    }
    let question:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions WHERE run_id=? AND status='open' AND (answerer='orchestrator' OR (asker_kind='orchestrator' AND blocks IN ('step','branch'))))",[&run.id],|r|r.get(0)).map_err(internal)?;
    seen.remove(&run.id);
    Ok(question || (open.is_empty() && failed::<S>(db, &run.id)?.is_empty()))
}
fn stuck<S: Store>(db: &Connection, root: &str) -> Result<Vec<RunRow>, CoreError> {
    let all = S::list_runs(db, None)?;
    let mut queue = std::collections::VecDeque::from([root.to_owned()]);
    let mut seen = HashSet::new();
    let mut live = vec![];
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            return Err(internal("publish tree run cycle"));
        }
        queue.extend(
            all.iter()
                .filter(|r| r.parent_run_id.as_deref() == Some(&id))
                .map(|r| r.id.clone()),
        );
        if let Some(run) = all.iter().find(|r| r.id == id)
            && !run.is_terminal()
        {
            live.push(run.clone());
        }
    }
    if unpaid_tree::<S>(db, root)?.is_none() {
        return Ok(vec![]);
    }
    for run in &live {
        if busy::<S>(db, run, &mut HashSet::new())? {
            return Ok(vec![]);
        }
    }
    Ok(live)
}
fn visit(row: &crate::model::StepRow) -> i64 {
    row.trigger
        .as_deref()
        .and_then(|t| t.strip_prefix("retry:"))
        .and_then(|s| s.split_once(':'))
        .and_then(|(n, _)| n.parse().ok())
        .unwrap_or(row.key.attempt)
}
fn retries_spent(rows: &[crate::model::StepRow], row: &crate::model::StepRow) -> bool {
    let same = |s: &&crate::model::StepRow| {
        s.key.step_id == row.key.step_id
            && s.key.branch == row.key.branch
            && (row.key.branch.is_empty() || visit(s) == visit(row))
    };
    rows.iter()
        .filter(same)
        .filter(|s| s.status == "failed" && s.advanced_at.is_some())
        .filter(|s| {
            rows.iter()
                .filter(same)
                .any(|later| later.key.attempt > s.key.attempt)
        })
        .count()
        >= 3
}
pub struct Hold {
    pub run: RunRow,
    pub failed: Vec<crate::model::StepRow>,
    pub retryable: bool,
}
/// Attention consumers can use the same tree and retry backstop as the engine.
pub fn holds<S: Store>(db: &Connection, live: &[RunRow]) -> Result<Vec<Hold>, CoreError> {
    let mut roots = HashSet::new();
    let mut out = vec![];
    for run in live {
        roots.insert(S::root_run_id(db, &run.id)?);
    }
    for root in roots {
        for run in stuck::<S>(db, &root)? {
            let failed = failed::<S>(db, &run.id)?;
            if failed.is_empty() {
                continue;
            }
            let rows = S::steps_of_run(db, &run.id)?;
            let retryable = failed.iter().any(|r| {
                !retries_spent(&rows, r)
                    && (r.key.branch.is_empty()
                        || (r.advanced_at.is_none()
                            && !rows.iter().any(|j| {
                                j.key.step_id == r.key.step_id
                                    && j.key.branch.is_empty()
                                    && j.key.attempt == visit(r)
                            })))
            });
            out.push(Hold {
                run,
                failed,
                retryable,
            });
        }
    }
    Ok(out)
}
pub fn dead_ends<S: Store>(db: &Connection, id: &str) -> Result<Vec<String>, CoreError> {
    let run = S::require_run(db, id)?;
    if run.is_terminal() {
        return Ok(vec![]);
    }
    let Some(def) = S::load_def(db, &run)? else {
        return Ok(vec![]);
    };
    let rows = S::steps_of_run(db, id)?;
    let failed = failed::<S>(db, id)?
        .into_iter()
        .filter(|r| {
            matches!(
                def.steps.get(&r.key.step_id),
                Some(StepDef::ChooseWorkflow(_))
            ) && retries_spent(&rows, r)
        })
        .collect::<Vec<_>>();
    if failed.is_empty() || stuck::<S>(db, &S::root_run_id(db, id)?)?.is_empty() {
        return Ok(vec![]);
    }
    let owned = owned_children::<S>(db, id)?;
    let mut out = vec![];
    for row in failed {
        for (step, child) in &owned {
            if step == &row.key.step_id
                && S::require_run(db, child)?.is_terminal()
                && unpaid_tree::<S>(db, child)?.is_some()
            {
                out.push(step.clone());
                break;
            }
        }
    }
    Ok(out)
}

fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let random = uuid::Uuid::new_v4();
    let mut id = prefix.to_owned();
    for index in [0, 1, 2, 3, 4, 5, 9, 10, 11, 12] {
        id.push(ALPHABET[usize::from(random.as_bytes()[index] % 32)] as char);
    }
    id
}

/// Every engine completion path, including a replan seed, shares the finish backstop.
pub fn finish_status<'a, S: Store>(
    db: &Connection,
    run: &RunRow,
    status: &'a str,
    reason: Option<Option<String>>,
    now: f64,
) -> Result<(&'a str, Option<Option<String>>), CoreError> {
    if status != "done" {
        return Ok((status, reason));
    }
    let status = finish::<S>(db, run, now)?;
    Ok((
        status,
        if status == "failed" {
            Some(Some("publishing was approved but did not happen".into()))
        } else {
            reason
        },
    ))
}

pub fn skip_allowed<S: Store>(db: &Connection, result: Option<&Value>) -> Result<bool, CoreError> {
    match child(result) {
        Some(id) => Ok(unpaid_tree::<S>(db, id)?.is_none()),
        None => Ok(true),
    }
}
