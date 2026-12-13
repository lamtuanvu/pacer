//! Bounded waits and cancellation-safe lease renewal. Dropping a wait clears only its own mark.
use crate::{
    attach, comment_ops,
    comments::{self, text},
    err,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture, params},
};
use rusqlite::{TransactionBehavior, params as sql};
use serde_json::{Value, json};
use std::time::Duration;
struct Waiting {
    ctx: Ctx,
    id: String,
    view: String,
    lease: String,
    serial: String,
}
fn last(db: &rusqlite::Connection, id: &str, lease: &str) -> Result<Option<f64>, CoreError> {
    db.query_row(
        "SELECT MAX(until) FROM canvas_native_waits WHERE project_id=? AND lease=?",
        sql![id, lease],
        |r| r.get(0),
    )
    .map_err(crate::internal)
}
fn mark(
    db: &rusqlite::Connection,
    ctx: &Ctx,
    id: &str,
    view: &str,
    lease: &str,
) -> Result<(), CoreError> {
    let until = last(db, id, lease)?;
    if db.execute("UPDATE canvas_attachments SET waiting_until=?,last_seen_at=? WHERE project_id=? AND view=? AND lease=?",sql![until,ctx.now,id,view,lease]).map_err(crate::internal)?==0 {return Err(err(Code::NotAllowed,"You are not attached under this lease."));}
    Ok(())
}
impl Waiting {
    fn start(ctx: &Ctx, a: &Value, until: f64) -> Result<Self, CoreError> {
        let id = text(a, "projectId");
        let view = text(a, "view");
        let lease = text(a, "lease");
        let serial = comments::new_id("cwt");
        let mut db = comments::db(ctx)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(crate::internal)?;
        tx.execute("DELETE FROM canvas_native_waits WHERE until<=?1 OR last_seen_at<=?2 OR NOT EXISTS(SELECT 1 FROM canvas_attachments a WHERE a.project_id=canvas_native_waits.project_id AND a.lease=canvas_native_waits.lease)",sql![ctx.now,ctx.now-attach::STALE_S]).map_err(crate::internal)?;
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM canvas_native_waits WHERE project_id=? AND lease=?",
                sql![id, lease],
                |r| r.get(0),
            )
            .map_err(crate::internal)?;
        if count >= 4 {
            return Err(err(Code::Conflict, "This lease already has 4 waits open."));
        }
        tx.execute("INSERT INTO canvas_native_waits(id,project_id,lease,until,last_seen_at) VALUES(?,?,?,?,?)",sql![serial,id,lease,until,ctx.now]).map_err(crate::internal)?;
        mark(&tx, ctx, id, view, lease)?;
        tx.commit().map_err(crate::internal)?;
        Ok(Self {
            ctx: ctx.clone(),
            id: id.into(),
            view: view.into(),
            lease: lease.into(),
            serial,
        })
    }
    fn renew(&mut self, ctx: &Ctx) -> Result<(), CoreError> {
        let mut db = comments::db(ctx)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(crate::internal)?;
        tx.execute(
            "UPDATE canvas_native_waits SET last_seen_at=? WHERE id=?",
            sql![ctx.now, self.serial],
        )
        .map_err(crate::internal)?;
        mark(&tx, ctx, &self.id, &self.view, &self.lease)?;
        tx.commit().map_err(crate::internal)
    }
}
impl Drop for Waiting {
    fn drop(&mut self) {
        let ctx = self.ctx.at_now();
        let cleanup = || -> Result<(), CoreError> {
            let mut db = comments::db(&ctx)?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(crate::internal)?;
            tx.execute("DELETE FROM canvas_native_waits WHERE id=?", [&self.serial])
                .map_err(crate::internal)?;
            // Rows from every native door, not this process's snapshot, decide the last wait.
            if let Some(a) = attach::of(&tx, &self.id, &self.view)?
                && a["lease"] == self.lease
            {
                mark(&tx, &ctx, &self.id, &self.view, &self.lease)?;
            }
            tx.commit().map_err(crate::internal)?;
            if crate::store::project(&db, &self.id)?["token"] != "" {
                attach::publish(&ctx, &self.id, &self.view)?;
            }
            Ok(())
        };
        if let Err(e) = cleanup() {
            eprintln!("canvas wait cleanup: {}", e.message);
        }
    }
}
pub(crate) fn holders(
    db: &rusqlite::Connection,
    id: &str,
    lease: Option<&str>,
    me: &str,
) -> Result<Vec<Value>, CoreError> {
    Ok(attach::list(db, id)?
        .into_iter()
        .filter(|a| {
            a["participant"] == me && (me.starts_with("task:") || a["lease"].as_str() == lease)
        })
        .collect())
}
pub fn wait(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = comment_ops::clean(p, &["id", "view", "lease", "timeout_s", "confirm"])?;
        let _: pacer_canvas_protocol::CanvasCommentWaitParams = params(p.clone())?;
        let timeout = p["timeout_s"].as_u64().unwrap_or(600);
        if !(1..=3000).contains(&timeout) {
            return Err(crate::invalid("timeout_s must be between 1 and 3000"));
        }
        let (ctx, me) = comment_ops::identity(ctx)?;
        let check = |ctx: &Ctx| -> Result<Value, CoreError> {
            let (_, current) = comment_ops::identity(ctx)?;
            let db = comments::db(ctx)?;
            comment_ops::access(ctx, &db, text(&p, "id"))?;
            attach::held(
                &db,
                text(&p, "id"),
                text(&p, "lease"),
                &current,
                p["view"].as_str(),
            )
        };
        let start = ctx.at_now();
        let held = check(&start)?;
        let mut guard = Waiting::start(&start, &held, start.now + timeout as f64)?;
        attach::publish(&start, text(&p, "id"), text(&held, "view"))?;
        let end = tokio::time::Instant::now() + Duration::from_secs(timeout);
        let mut renewed = tokio::time::Instant::now();
        let mut confirmation = p["confirm"].as_str();
        loop {
            let ctx = ctx.at_now();
            check(&ctx)?;
            let db = comments::db(&ctx)?;
            let helds = if held["taskId"].is_null() {
                vec![held.clone()]
            } else {
                holders(&db, text(&p, "id"), Some(text(&held, "lease")), &me)?
            };
            let mut threads = Vec::new();
            for a in helds {
                if let Some(confirm) = confirmation {
                    crate::deliver::confirm(&ctx, &a, Some(confirm), &[])?;
                }
                threads.extend(crate::deliver::take(&ctx, &a)?);
            }
            confirmation = None;
            let hand = crate::deliver::hand_over(&db, &threads)?;
            let threads = threads
                .into_iter()
                .filter_map(comments::agent_thread)
                .collect::<Vec<_>>();
            if !threads.is_empty() || tokio::time::Instant::now() >= end {
                return Ok(
                    json!({"participant":me,"threads":threads,"hand_over":hand,"timedOut":threads.is_empty()}),
                );
            }
            if renewed.elapsed() >= Duration::from_secs(30) {
                guard.renew(&ctx)?;
                attach::publish(&ctx, text(&p, "id"), text(&held, "view"))?;
                renewed = tokio::time::Instant::now();
            }
            tokio::time::sleep(
                Duration::from_millis(500)
                    .min(end.saturating_duration_since(tokio::time::Instant::now())),
            )
            .await;
        }
    })
}
