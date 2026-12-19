//! `onRunEnded` (`src/messaging/turns.ts`): after a run settles, report to the task's reader
//! once per attempt, then deliver anything that arrived meanwhile. A turn whose run never
//! claimed its messages is not restarted, and its senders learn why; a rejected resume is
//! replayed once.
use crate::{Source, bridge, deliver, open, store_error};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_hooks::{HookFuture, MessageTurnHooks, RunEnd};
use pacer_messaging_ops::msg_ops::truthy;
use pacer_store::{TaskStore, messages};
use serde_json::{Value, json};

/// The longest report body kept, from its end.
const REPORT_BYTES: usize = 64 * 1024;

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// The supervisor's run-end hook (S1.H): the runner calls it once the outcome is committed.
pub struct MessageTurns {
    pub ctx: Ctx,
}

impl MessageTurnHooks for MessageTurns {
    fn on_run_ended<'a>(&'a self, end: &'a RunEnd) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let ctx = self.ctx.at_now();
            if let Err(error) = on_run_ended(&ctx, &end.task.id) {
                eprintln!(
                    "pacer: message report for {} failed: {}",
                    end.task.id, error.message
                );
            }
            release_disk(&ctx, &end.task.id);
        })
    }
}

/// A task reached a final state: its build output and, when clean, its worktree go now, before any
/// review (`autoSettleTask`, #1538). On its own thread, so the next queued task never waits for a
/// large `target/` to be deleted. Best effort: the hourly sweep repeats it. It lives on this hook
/// because the runner sits beside `pacer-cleanup` in the layering and calls only its hooks.
fn release_disk(ctx: &Ctx, id: &str) {
    let (ctx, id) = (ctx.at_now(), id.to_owned());
    let _ = std::thread::Builder::new()
        .name(format!("settle-{id}"))
        .spawn(move || {
            pacer_cleanup::settle::save_review_diff(&ctx, &id);
            pacer_cleanup::settle::auto_settle_task(&ctx, &id, None, true);
        });
}

/// Who reads this task's run-end report. Managed work children report through
/// `dispatch.review`; any other task reports to its parent (its origin, else the source's
/// default: the planner or the human).
pub(crate) fn report_reader(store: &mut TaskStore, id: &str) -> Result<Option<String>, CoreError> {
    if work_parent(store, id)?.is_some() {
        return Ok(None);
    }
    messages::parent_of(store, &format!("task:{id}")).map_err(store_error)
}

pub(crate) fn work_parent(store: &mut TaskStore, id: &str) -> Result<Option<String>, CoreError> {
    let db = store.connection().map_err(store_error)?;
    Ok(db
        .query_row(
            "SELECT parent_id FROM work_nodes WHERE task_id=?",
            [id],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .filter(|p| !p.is_empty()))
}

/// An agent CLI's JSON error result (Claude's stream-json) as one readable line.
fn readable(body: &str) -> String {
    body.split('\n')
        .map(|line| {
            let t = line.trim_start();
            if !(t.starts_with('{') && t.contains("\"type\"") && t.contains("\"result\"")) {
                return line.to_owned();
            }
            let Ok(r) = serde_json::from_str::<Value>(line) else {
                return line.to_owned();
            };
            if r["type"] != "result" {
                return line.to_owned();
            }
            let subtype = r["subtype"].as_str().unwrap_or("");
            if r["is_error"] != json!(true) && !subtype.starts_with("error") {
                return r["result"].as_str().map_or(line.to_owned(), str::to_owned);
            }
            let errors: Vec<&str> = r["errors"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let detail = if errors.is_empty() {
                r["result"].as_str().unwrap_or("no details").to_owned()
            } else {
                errors.join("; ")
            };
            format!(
                "Agent error ({}): {detail}",
                if subtype.is_empty() { "error" } else { subtype }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last `max` bytes of `text`, on a character boundary.
fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// `report`: one message from the task to `to`, once per request id; a new report is delivered
/// (the reader may be a task that takes a turn).
pub(crate) fn report(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    to: &str,
    head: &str,
    body: &str,
    request_id: &str,
) -> Result<(), CoreError> {
    let from = format!("task:{id}");
    let root = messages::root_of(store, &from).map_err(store_error)?;
    let readable = readable(body);
    let text = format!("{head} {}", tail(&readable, REPORT_BYTES));
    let new = messages::NewMessage {
        task_id: Some(id),
        root_id: &root,
        from: &from,
        to,
        kind: "report",
        body: text.trim(),
        reply_to: None,
        request_id: Some(request_id),
        held: false,
    };
    let (message, duplicate) = messages::insert(store, &new, ctx.now).map_err(store_error)?;
    if !duplicate {
        bridge::publish_message(ctx, &message);
        deliver(
            ctx,
            to,
            None,
            Source {
                automatic: true,
                replay: false,
            },
        )?;
    }
    Ok(())
}

/// A report the agent itself sent, as opposed to one pacer wrote for an earlier run.
pub(crate) fn agent_report(m: &Value) -> bool {
    text(m, "kind") == Some("report")
        && !text(m, "requestId")
            .is_some_and(|r| r.starts_with("report:") || r.starts_with("undelivered:"))
}

/// The turn's attempt resumed a session and the agent CLI rejected it: a nonzero exit, or a
/// resume error in its report.
fn rejected_resume(t: &Value, resumed: bool) -> bool {
    let Some(attempt) = t["attempts"].as_array().and_then(|a| a.last()) else {
        return false;
    };
    if !resumed
        || truthy(attempt.get("timedOut"))
        || truthy(attempt.get("limitHit"))
        || matches!(text(t, "state"), Some("stopped" | "needs_input" | "limit"))
    {
        return false;
    }
    let report = t
        .pointer("/result/report")
        .and_then(Value::as_str)
        .unwrap_or("");
    attempt["exitCode"].as_i64().is_some_and(|c| c != 0)
        || report.contains("No conversation found")
        || report.contains("error_during_execution")
}

/// The run of task `id` ended: report it, then start what waits.
pub fn on_run_ended(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    let mut store = open(ctx)?;
    let Some(t) = store.read(id).map_err(store_error)? else {
        return Ok(());
    };
    let state = text(&t, "state").unwrap_or_default().to_owned();
    if text(&t, "interactionMode") == Some("conversation")
        || matches!(state.as_str(), "queued" | "running")
    {
        return Ok(());
    }
    let attempts = t["attempts"].as_array().cloned().unwrap_or_default();
    let last = attempts.last().cloned().unwrap_or(Value::Null);
    let pending_turn = t.get("pendingTurn").filter(|p| p.is_object()).cloned();
    let previous = messages::last_turn(&mut store, id).map_err(store_error)?;
    // Called again for a run whose turn already ended: that call reported it.
    if pending_turn.is_none()
        && let Some((Some(ended), _)) = &previous
        && *ended >= last["endedAt"].as_f64().unwrap_or(0.0)
    {
        return Ok(());
    }
    let turn_id = pending_turn
        .as_ref()
        .and_then(|p| text(p, "id"))
        .map_or_else(|| format!("{id}#{}", attempts.len()), str::to_owned);
    // A report for this attempt was already written: nothing more to do (a second call).
    if pending_turn.is_none()
        && messages::by_request(
            &mut store,
            &format!("task:{id}"),
            &format!("report:{turn_id}"),
        )
        .map_err(store_error)?
        .is_some()
    {
        return Ok(());
    }
    let limited = state == "limit" || truthy(last.get("limitHit"));
    let parent = report_reader(&mut store, id)?;
    let mut restart = !limited
        && previous
            .as_ref()
            .and_then(|(_, outcome)| outcome.as_deref())
            != Some("undelivered");
    let mut turn_messages: Vec<Value> = Vec::new();
    let mut rejected = false;
    if let Some(p) = &pending_turn {
        turn_messages = messages::claimed(&mut store, &turn_id).map_err(store_error)?;
        let claimed = !turn_messages.is_empty();
        let outcome = if claimed {
            state.as_str()
        } else {
            "undelivered"
        };
        messages::end_turn(&mut store, &turn_id, outcome, ctx.now).map_err(store_error)?;
        store
            .update_current(id, ctx.now, |x| {
                if let Some(m) = x.as_object_mut() {
                    m.remove("pendingTurn");
                }
                Ok(())
            })
            .map_err(store_error)?;
        restart = !limited && claimed;
        if limited {
            messages::release_turn(&mut store, &turn_id).map_err(store_error)?;
        } else if !claimed {
            // The run ended before it picked up the messages: they stay pending.
            if let Some(parent) = &parent {
                let report_text = t
                    .pointer("/result/report")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let why: Vec<&str> = report_text
                    .trim()
                    .split('\n')
                    .filter(|l| !l.is_empty())
                    .collect();
                let why = why[why.len().saturating_sub(5)..].join("\n");
                let body = if why.is_empty() {
                    String::new()
                } else {
                    format!("\n\n{why}")
                };
                report(
                    ctx,
                    &mut store,
                    id,
                    parent,
                    &format!(
                        "[not delivered] The run for task {id} ended ({state}) before it received your messages; they are still pending."
                    ),
                    &body,
                    &format!("undelivered:{turn_id}"),
                )?;
            }
            return Ok(());
        } else if p.get("replay") != Some(&json!(true))
            && rejected_resume(&t, p.get("session").is_some())
        {
            // A rejected resume: put the messages back and replay the thread once.
            rejected = true;
            messages::release_turn(&mut store, &turn_id).map_err(store_error)?;
            drop(store);
            let again = deliver(
                ctx,
                &format!("task:{id}"),
                None,
                Source {
                    automatic: true,
                    replay: true,
                },
            )?;
            if again["delivery"] == "turn_started" {
                return Ok(());
            }
            store = open(ctx)?;
            restart = false;
        }
    }
    let since = pending_turn
        .as_ref()
        .and_then(|p| p["at"].as_f64())
        .or_else(|| attempts.first().and_then(|a| a["startedAt"].as_f64()))
        .or_else(|| t["createdAt"].as_f64())
        .unwrap_or(0.0);
    let me = format!("task:{id}");
    let reported = messages::sent_since(&mut store, &me, since)
        .map_err(store_error)?
        .iter()
        .any(|m| parent.as_deref() == text(m, "to") && agent_report(m));
    if !limited && state != "needs_input" {
        let result = t.pointer("/result/report").and_then(Value::as_str);
        let body = if rejected {
            format!(
                "The agent could not resume its session, and a replay could not start; your messages are still pending.\n\n{}",
                result.unwrap_or("")
            )
        } else {
            result.map_or_else(|| format!("Run ended: {state}"), str::to_owned)
        };
        let head = format!("[{state}]");
        if let Some(parent) = &parent
            && !reported
        {
            report(
                ctx,
                &mut store,
                id,
                parent,
                &head,
                &body,
                &format!("report:{turn_id}"),
            )?;
        }
        // Senders other than the reader wait for a reply too; a report is never echoed back
        // to the task that sent one.
        let mut others: Vec<String> = Vec::new();
        for m in &turn_messages {
            let from = text(m, "from").unwrap_or_default();
            if Some(from) != parent.as_deref()
                && from != me
                && from != "broker"
                && text(m, "kind") != Some("report")
                && !others.iter().any(|o| o == from)
            {
                others.push(from.to_owned());
            }
        }
        for to in others {
            report(
                ctx,
                &mut store,
                id,
                &to,
                &head,
                &body,
                &format!("report:{turn_id}:{to}"),
            )?;
        }
    }
    if restart {
        drop(store);
        deliver(
            ctx,
            &me,
            None,
            Source {
                automatic: true,
                replay: false,
            },
        )?;
    }
    Ok(())
}
