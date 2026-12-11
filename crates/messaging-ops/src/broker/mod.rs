//! Messaging reconciliation, called by one single-flight service scheduler loop.
//! Effects above this crate's layer (delivery, stopping, caller wake and events) are injected.
pub mod hooks;
pub mod snapshot;
pub mod store;
use crate::{msg_ops::truthy, policy};
use pacer_foundation::Ctx;
use pacer_store::{StoreError, TaskStore, messages};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use snapshot::{Snapshot, Stall};
use store::Row;

pub type Result<T> = std::result::Result<T, StoreError>;
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn number(v: &Value, key: &str, default: f64) -> f64 {
    v[key].as_f64().unwrap_or(default)
}

/// Above-layer effects. A nudge always calls ordinary delivery, never steering.
pub trait Effects {
    fn can_spend(&mut self, task: Option<&Value>) -> bool;
    fn deliver(&mut self, to: &str) -> Result<String>;
    /// Stop only if the task still names the run observed in this snapshot.
    fn stop(&mut self, task: &Value, pings: Option<i64>) -> Result<()>;
    fn publish(&mut self, node: &str, row: Option<Value>);
    fn review(&mut self, _task: &Value) -> Result<()> {
        Ok(())
    }
    /// `sent`, `resumed`, `busy`, `gone`, or `unavailable`; absent host capability fails closed.
    fn caller_wake(&mut self, _task: &Value, _question: Option<&str>) -> &'static str {
        "unavailable"
    }
}
#[derive(Debug, Default)]
pub struct Report {
    pub stalls: usize,
    pub actions: usize,
}
fn progress_mark(db: &mut TaskStore, stall: &Stall, s: &Snapshot) -> Result<String> {
    let n = s.tasks.iter().find(|n| n.node == stall.node);
    let t = n.map(|n| &n.value).unwrap_or(&Value::Null);
    let last: Option<String> = db
        .connection()?
        .query_row(
            "SELECT id FROM messages WHERE sender=? AND kind<>'nudge' ORDER BY id DESC LIMIT 1",
            [&stall.node],
            |r| r.get(0),
        )
        .optional()?;
    let moved = if matches!(stall.reason, "no_progress" | "silent_prompt") {
        n.map(|n| json!(n.progress)).unwrap_or(Value::Null)
    } else {
        t["progress"]["lastOutputAt"].clone()
    };
    let pending = if stall.reason == "caller_decision" {
        json!(stall.blocking)
    } else {
        Value::Null
    };
    let attempt = if stall.reason == "silent_prompt" {
        json!(number(&t["run"], "attempt", 0.0))
    } else {
        Value::Null
    };
    Ok(json!([
        t["state"],
        t["attempts"].as_array().map(Vec::len),
        t["settledAt"],
        moved,
        last,
        pending,
        attempt
    ])
    .to_string())
}
fn backoff(config: &Value, n: i64) -> f64 {
    (number(config, "interval_s", 60.0) * 2_f64.powf(n as f64)).min(number(
        config,
        "backoff_max_s",
        900.0,
    ))
}
fn people(r: &str) -> bool {
    matches!(r, "unread_external" | "unread_human" | "caller_decision")
}
fn cycle_nudges(db: &mut TaskStore, node: &str, waiting: &str) -> Result<i64> {
    Ok(db.connection()?.query_row("SELECT COUNT(*) FROM messages WHERE sender='broker' AND recipient=? AND kind='nudge' AND body LIKE '%(cycle: %' AND created_at>COALESCE((SELECT MAX(created_at) FROM messages WHERE (sender=? AND kind='answer') OR (sender=? AND recipient=? AND kind IN ('question','answer'))),0)", rusqlite::params![node,node,waiting,node],|r|r.get(0))?)
}
fn nudge(
    ctx: &Ctx,
    db: &mut TaskStore,
    effects: &mut dyn Effects,
    node: &str,
    attempt: f64,
    n: i64,
    body: &str,
) -> Result<()> {
    let root = messages::root_of(db, node)?;
    let key = format!("nudge:{node}:a{attempt}:{}", n + 1);
    messages::insert(
        db,
        &messages::NewMessage {
            task_id: messages::task_of(node),
            root_id: &root,
            from: "broker",
            to: node,
            kind: "nudge",
            body,
            reply_to: None,
            request_id: Some(&key),
            held: false,
        },
        ctx.now,
    )?;
    effects.deliver(node)?;
    Ok(())
}
/// Mode must be available before reconciliation: an unavailable cache never spends tokens.
pub fn tick(ctx: &Ctx, mode: &str, effects: &mut dyn Effects) -> Result<Report> {
    let mut db = TaskStore::open(&ctx.pacer_home)?;
    let s = snapshot::build(ctx, &mut db)?;
    let stalls = snapshot::analyze(&s, ctx.now);
    for row in store::list(&mut db)? {
        if row.reason.is_empty() || stalls.iter().any(|s| s.node == row.node) {
            continue;
        }
        let retain = row.reason == "silent_prompt"
            && s.tasks.iter().any(|n| {
                n.node == row.node
                    && text(&n.value, "state") == "running"
                    && n.value["run"].is_object()
            })
            && row.progress_mark.as_deref()
                == Some(
                    progress_mark(
                        &mut db,
                        &Stall {
                            node: row.node.clone(),
                            reason: "silent_prompt",
                            blocking: vec![],
                            waiting_on: None,
                            deepest: None,
                        },
                        &s,
                    )?
                    .as_str(),
                );
        if !retain {
            store::clear(&mut db, &row.node)?;
            effects.publish(&row.node, None);
        }
    }
    let mut report = Report {
        stalls: stalls.len(),
        actions: 0,
    };
    for stall in stalls {
        let node = &stall.node;
        let root = if messages::task_of(node).is_some() {
            Some(messages::root_of(&mut db, node)?)
        } else {
            None
        };
        let policy = policy::effective(&mut policy::Store::new(&ctx.pacer_home), root.as_deref())?;
        let config = &policy["config"]["liveness"];
        let allowed = config["nudge_in_modes"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == mode));
        let wake_allowed = config["caller_wake_in_modes"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == mode));
        let max = number(config, "max_nudges", 3.0) as i64;
        let old = store::get(&mut db, node)?;
        let mark = progress_mark(&mut db, &stall, &s)?;
        let seen = s.tasks.iter().find(|n| n.node == *node);
        let t = seen.map(|n| &n.value);
        let changed = old
            .as_ref()
            .is_none_or(|r| r.progress_mark.as_deref() != Some(&mark) || r.reason != stall.reason);
        let spent = if stall.reason == "cycle" {
            cycle_nudges(&mut db, node, stall.waiting_on.as_deref().unwrap_or(node))?
        } else {
            0
        };
        let mut row = if !changed {
            old.clone().ok_or(StoreError::InvalidRecord)?
        } else {
            Row {
                node: node.clone(),
                reason: stall.reason.into(),
                since: seen.map_or(ctx.now, |n| match stall.reason {
                    "no_progress" => n.progress,
                    "silent_prompt" => n.silent_since,
                    _ => ctx.now,
                }),
                attempts: 0,
                nudges: spent,
                next_at: ctx.now
                    + if spent == 0 {
                        number(config, "interval_s", 60.0)
                    } else {
                        backoff(config, spent)
                    },
                progress_mark: Some(mark),
                stalled_at: None,
                escalated_at: None,
                hook_set: None,
                hook_blocks: 0,
            }
        };
        if let Some(old) = &old
            && changed
            && people(&old.reason)
            && people(stall.reason)
        {
            if old.reason != stall.reason {
                row.since = row.since.min(old.since);
            }
            row.stalled_at = old.stalled_at;
            row.escalated_at = old.escalated_at;
        }
        let nudged = matches!(
            stall.reason,
            "cycle" | "idle_run" | "no_progress" | "silent_prompt"
        );
        let spend = (!nudged && stall.reason != "undelivered") || effects.can_spend(t);
        // Planner turns are engine-owned, never normal message turns.
        let planner = seen.is_some_and(|n| n.planner);
        let can_nudge = allowed && !planner;
        if ctx.now < row.next_at && nudged && can_nudge && spend && max > 0 {
            store::upsert(&mut db, &row)?;
            continue;
        }
        if ctx.now < row.next_at && !changed {
            continue;
        }
        let mut acted = false;
        let mut stalled = false;
        if stall.reason == "undelivered" {
            if !allowed || !spend {
                stalled = true;
            } else {
                let result = effects.deliver(node)?;
                acted = true;
                stalled = planner
                    || ["cap", "no_session", "closed", "live_unavailable"]
                        .contains(&result.as_str());
            }
        } else if nudged {
            if !can_nudge || !spend {
                stalled = true;
            } else if row.nudges < max {
                let body=match stall.reason {
                    "no_progress"=>Some(format!("pacer: no progress for {} min. Report progress, ask your parent, or report a blocker.",s.no_progress_s/60.0)),
                    "silent_prompt"=>Some("pacer: you are waiting at your prompt with no open question. Finish with `pacer report --outcome done|failed`, or ask a question via pacer.".into()),
                    "idle_run"=>{if let Some(t)=t && !seen.is_some_and(|n|n.held) {effects.stop(t,None)?;} Some("pacer: your run was idle. Resume the work, ask for help, or report progress.".into())},
                    "cycle" if stall.deepest.as_deref()==Some(node)=>Some(format!("pacer: your conversation is waiting on you (cycle: {node} → {} → {node}). Answer the open question, ask your parent, or report.",stall.waiting_on.as_deref().unwrap_or(node))),
                    _=>None,
                };
                if let Some(body) = body {
                    nudge(
                        ctx,
                        &mut db,
                        effects,
                        node,
                        t.map_or(0.0, |t| number(&t["run"], "attempt", 0.0)),
                        row.nudges,
                        &body,
                    )?;
                    row.nudges += 1;
                    acted = true;
                } else if stall.deepest.is_none() {
                    stalled = true;
                }
            } else if stall.reason == "no_progress" && !seen.is_some_and(|n| n.held) {
                if let Some(t) = t {
                    effects.stop(t, Some(row.nudges))?;
                    acted = true;
                }
            } else {
                stalled = true;
            }
        } else if stall.reason == "caller_decision" {
            let escalate = ctx.now >= row.since + number(config, "escalate_after_s", 900.0);
            if !wake_allowed {
                stalled = true;
                acted = true;
            } else if ctx.now >= row.since + number(config, "caller_wake_after_s", 300.0)
                && row.nudges < max
            {
                let mut wakeable: Vec<_> = s
                    .tasks
                    .iter()
                    .filter(|n| {
                        text(&n.value, "origin") == node
                            && snapshot::owes_decision(&n.value)
                            && truthy(n.value.get("callerReach"))
                    })
                    .collect();
                wakeable.sort_by(|a, b| {
                    number(&a.value, "settledAt", 0.0)
                        .total_cmp(&number(&b.value, "settledAt", 0.0))
                        .then(a.node.cmp(&b.node))
                });
                let choice = wakeable.into_iter().find_map(|n| {
                    let q = s
                        .questions
                        .iter()
                        .find(|q| {
                            text(q, "taskId") == text(&n.value, "id") && text(q, "to") == node
                        })
                        .map(|q| text(q, "id"));
                    (text(&n.value, "state") != "needs_input" || q.is_some()).then_some((n, q))
                });
                let result =
                    choice.map_or("unavailable", |(n, q)| effects.caller_wake(&n.value, q));
                match result {
                    "sent" | "resumed" => {
                        row.nudges += 1;
                        acted = true;
                    }
                    "busy" if !escalate => row.next_at = ctx.now,
                    "unavailable" if !escalate => {
                        row.next_at = row.since + number(config, "escalate_after_s", 900.0)
                    }
                    _ if escalate => {
                        stalled = true;
                        acted = true;
                    }
                    _ => {}
                }
            } else if escalate {
                stalled = true;
                acted = true;
            }
        } else if people(stall.reason) {
            if !allowed || ctx.now >= row.since + number(config, "escalate_after_s", 900.0) {
                row.escalated_at.get_or_insert(ctx.now);
                acted = true;
            }
            if stall.reason == "unread_human" {
                acted = true;
            }
        }
        if acted {
            row.attempts += 1;
            row.next_at = ctx.now + backoff(config, if nudged { row.nudges } else { row.attempts });
            report.actions += 1;
        }
        if stalled
            || nudged && row.nudges >= max
            || stall.reason == "undelivered" && acted && row.attempts >= max
        {
            row.stalled_at.get_or_insert(ctx.now);
            row.escalated_at.get_or_insert(ctx.now);
            if let Some(t) = t
                && matches!(text(t, "state"), "done" | "partial")
                && !truthy(t.get("review"))
                && !truthy(t.get("reviewRequest"))
            {
                effects.review(t)?;
            }
        }
        store::upsert(&mut db, &row)?;
        if (row.stalled_at.is_some() || row.escalated_at.is_some())
            && (acted
                || old.as_ref().is_none_or(|o| {
                    o.stalled_at != row.stalled_at || o.escalated_at != row.escalated_at
                }))
        {
            effects.publish(node, Some(row.value()));
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
