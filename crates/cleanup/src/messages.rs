//! A resolved task still open for messages keeps its worktree: its next turn resumes there.
use crate::chain::{id, truthy};
use pacer_foundation::Ctx;
use pacer_messaging_ops::{msg_ops::is_closed, msg_writes::turn_capable};
use pacer_store::TaskStore;
use serde_json::Value;

const AWAITING_TURN: &str = "task has messages waiting for its next turn; review, dismiss or close it (pacer msg close) to clean";
const DAY_S: f64 = 86_400.0;

/// `awaitingTurn`: undelivered messages to the task, or its questions not yet answered.
fn awaiting_turn(store: &mut TaskStore, task: &str) -> i64 {
    let to = format!("task:{task}");
    store
        .connection()
        .ok()
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM messages WHERE (recipient=?1 AND status IN ('pending','held')) OR (sender=?1 AND kind='question' AND status IN ('pending','delivered'))",
                [to],
                |r| r.get::<_, i64>(0),
            )
            .ok()
        })
        .unwrap_or(0)
}

/// `lastMessageAt`: when the task's thread last changed, or `None` without messages.
fn last_message_at(store: &mut TaskStore, task: &str) -> Option<f64> {
    store.connection().ok().and_then(|db| {
        db.query_row(
            "SELECT MAX(created_at) FROM messages WHERE task_id=?1",
            [task],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    })
}

/// `messaging.keep_worktree_days` of the strategy, or its default.
fn keep_worktree_days(ctx: &Ctx) -> f64 {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    strategy
        .as_ref()
        .and_then(|s| s.pointer("/messaging/keep_worktree_days"))
        .and_then(Value::as_f64)
        .unwrap_or_else(|| {
            pacer_config::strategy::default_messaging_config()["keep_worktree_days"]
                .as_f64()
                .unwrap_or(7.0)
        })
}

/// Why a resolved task open for messages keeps its worktree, or `None`. Only a local direct
/// task with a headless executor can take a message turn: it is kept while messages wait for
/// the turn and for `keep_worktree_days` after the last message or run end.
pub fn kept_for_messages(ctx: &Ctx, store: &mut TaskStore, t: &Value) -> Option<String> {
    if is_closed(t)
        || t.get("interactionMode").and_then(Value::as_str) == Some("conversation")
        || !turn_capable(ctx, t)
    {
        return None;
    }
    if truthy(t.get("pendingTurn")) || awaiting_turn(store, id(t)) > 0 {
        return Some(AWAITING_TURN.to_owned());
    }
    let days = keep_worktree_days(ctx);
    let at = |v: Option<&Value>| v.and_then(Value::as_f64).unwrap_or(0.0);
    let last = last_message_at(store, id(t))
        .unwrap_or(0.0)
        .max(at(t
            .get("attempts")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
            .and_then(|a| a.get("endedAt"))))
        .max(at(t.get("settledAt")));
    if days == 0.0 || ctx.now - last >= days * DAY_S {
        return None;
    }
    let plural = if days == 1.0 { "" } else { "s" };
    Some(format!(
        "task is open for messages (last activity under {days} day{plural} ago); review, dismiss or close it (pacer msg close) to clean"
    ))
}
