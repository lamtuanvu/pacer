//! One attachment per view. Only attach returns its secret lease; all other projections omit it.
use crate::{
    comment_ops,
    comments::{self, text},
    err, internal,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture, params},
};
use rusqlite::{Connection, OptionalExtension, params as sql};
use serde_json::{Value, json};
pub const STALE_S: f64 = 60.0;
fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"projectId":r.get::<_,String>(0)?,"view":r.get::<_,String>(1)?,"lease":r.get::<_,String>(2)?,"participant":r.get::<_,String>(3)?,"taskId":r.get::<_,Option<String>>(4)?,"hookFamily":r.get::<_,Option<String>>(5)?,"kind":r.get::<_,String>(6)?,"ref":r.get::<_,String>(7)?,"attachedAt":r.get::<_,f64>(8)?,"lastSeenAt":r.get::<_,f64>(9)?,"waitingUntil":r.get::<_,Option<f64>>(10)?}),
    )
}
const COLS: &str = "project_id,view,lease,participant,task_id,hook_family,kind,ref,attached_at,last_seen_at,waiting_until";
pub fn of(db: &Connection, id: &str, view: &str) -> Result<Option<Value>, CoreError> {
    db.query_row(
        &format!("SELECT {COLS} FROM canvas_attachments WHERE project_id=? AND view=?"),
        sql![id, view],
        row,
    )
    .optional()
    .map_err(internal)
}
pub fn list(db: &Connection, id: &str) -> Result<Vec<Value>, CoreError> {
    db.prepare(&format!(
        "SELECT {COLS} FROM canvas_attachments WHERE project_id=? ORDER BY view"
    ))
    .map_err(internal)?
    .query_map([id], row)
    .map_err(internal)?
    .collect::<Result<_, _>>()
    .map_err(internal)
}
pub fn by_lease(db: &Connection, id: &str, lease: &str) -> Result<Option<Value>, CoreError> {
    db.query_row(
        &format!("SELECT {COLS} FROM canvas_attachments WHERE project_id=? AND lease=?"),
        sql![id, lease],
        row,
    )
    .optional()
    .map_err(internal)
}
pub fn held(
    db: &Connection,
    id: &str,
    lease: &str,
    me: &str,
    view: Option<&str>,
) -> Result<Value, CoreError> {
    by_lease(db, id, lease)?
        .filter(|a| a["participant"] == me && view.is_none_or(|v| a["view"] == v))
        .ok_or_else(|| {
            err(Code::NotAllowed, "You are not attached under this lease.")
                .hint("Attach with canvas.attach and pass the lease it returns.")
        })
}
pub fn is_waiting(a: &Value, now: f64) -> bool {
    a["waitingUntil"]
        .as_f64()
        .is_some_and(|until| now < until.min(a["lastSeenAt"].as_f64().unwrap_or(0.0) + STALE_S))
}
pub fn stale(a: &Value, now: f64) -> bool {
    now - a["lastSeenAt"].as_f64().unwrap_or(0.0) >= STALE_S
}
pub fn public(ctx: &Ctx, mut a: Value) -> Result<Value, CoreError> {
    a["stale"] = stale(&a, ctx.now).into();
    a["waiting"] = is_waiting(&a, ctx.now).into();
    let holder = if let Some(id) = a["taskId"].as_str() {
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        let t = store.read(id).map_err(internal)?.unwrap_or(Value::Null);
        json!({"taskState":t["state"],"worktreeExists":t["worktree"].as_str().is_some_and(|p|std::path::Path::new(p).exists())})
    } else {
        Value::Null
    };
    a["holder"] = holder;
    a.as_object_mut().map(|a| a.remove("lease"));
    Ok(a)
}
pub fn attach(
    ctx: &Ctx,
    id: &str,
    view: &str,
    me: &str,
    lease: Option<&str>,
) -> Result<Value, CoreError> {
    let mut db = comments::db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    if let Some(cur) = of(&tx, id, view)? {
        if lease == cur["lease"].as_str() && lease.is_some() {
            if cur["participant"] != me {
                return Err(err(
                    Code::NotAllowed,
                    "You are not attached under this lease.",
                ));
            }
            tx.execute(
                "UPDATE canvas_attachments SET last_seen_at=? WHERE project_id=? AND view=?",
                sql![ctx.now, id, view],
            )
            .map_err(internal)?;
            let mut a = cur;
            a["lastSeenAt"] = ctx.now.into();
            tx.commit().map_err(internal)?;
            return Ok(a);
        }
        if !stale(&cur, ctx.now) {
            return Err(err(
                Code::Conflict,
                format!(
                    "view {view} is attached by {} (lease held for {}s)",
                    text(&cur, "participant"),
                    (ctx.now - cur["attachedAt"].as_f64().unwrap_or(ctx.now))
                        .max(0.0)
                        .round()
                ),
            ));
        }
    }
    let task = me.strip_prefix("task:");
    let hook = if me.starts_with("external:claude-code") {
        Some("claude-code")
    } else if me.starts_with("external:codex") {
        Some("codex")
    } else {
        None
    };
    tx.execute("INSERT OR REPLACE INTO canvas_attachments(project_id,view,lease,participant,task_id,hook_family,kind,ref,attached_at,last_seen_at,waiting_until) VALUES(?,?,?,?,?,?,?,?,?,?,NULL)",sql![id,view,comments::new_id("cat"),me,task,hook,if task.is_some(){"task"}else{"session"},task.unwrap_or(me),ctx.now,ctx.now]).map_err(internal)?;
    let a = of(&tx, id, view)?.ok_or_else(|| internal("attachment disappeared"))?;
    tx.commit().map_err(internal)?;
    Ok(a)
}
pub fn mark_waiting(
    ctx: &Ctx,
    id: &str,
    view: &str,
    lease: &str,
    until: Option<f64>,
) -> Result<(), CoreError> {
    if comments::db(ctx)?.execute("UPDATE canvas_attachments SET waiting_until=?,last_seen_at=? WHERE project_id=? AND view=? AND lease=?",sql![until,ctx.now,id,view,lease]).map_err(internal)?==0 {return Err(err(Code::NotAllowed,"You are not attached under this lease."));}
    Ok(())
}
pub fn publish(ctx: &Ctx, id: &str, view: &str) -> Result<(), CoreError> {
    let report = pacer_store::publish::publish_from(
        ctx,
        || {
            let run = || -> Result<Vec<Value>, CoreError> {
                let a = of(&comments::db(ctx)?, id, view)?;
                let key = format!("{id}/{view}");
                let data = if let Some(a) = a {
                    json!({"kind":"canvas_attachment","id":key,"value":public(ctx,a)?})
                } else {
                    json!({"kind":"canvas_attachment","id":key,"removed":true})
                };
                Ok(vec![json!({"type":"entity","data":data})])
            };
            run().map_err(|e| std::io::Error::other(e.message))
        },
        None,
        None,
    );
    if !report.errors.is_empty() {
        eprintln!(
            "canvas attachment publication: {}",
            report.errors.join("; ")
        );
    }
    Ok(())
}
pub fn attach_op(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = comment_ops::clean(p, &["id", "view", "lease"])?;
        let _: pacer_canvas_protocol::CanvasAttachParams = params(p.clone())?;
        let (ctx, me) = comment_ops::identity(ctx)?;
        if !me.starts_with("task:") && !me.starts_with("external:") {
            return Err(err(
                Code::NotAllowed,
                "Only an agent attaches to a canvas project.",
            ));
        }
        let db = comments::db(&ctx)?;
        let a = comment_ops::access(&ctx, &db, text(&p, "id"))?;
        let view = p["view"].as_str().unwrap_or(&a.view);
        if a.task.is_some() && view != a.view {
            return Err(err(
                Code::NotAllowed,
                format!("An executor attaches only to its own view, {}.", a.view),
            ));
        }
        if view != a.view
            && !crate::scan::state(&ctx, text(&p, "id"))?["views"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["view"] == view)
        {
            return Err(err(Code::NotFound, format!("unknown view {view}")));
        }
        if let Some(lease) = p["lease"].as_str()
            && by_lease(&db, text(&p, "id"), lease)?.is_some()
        {
            held(&db, text(&p, "id"), lease, &me, None)?;
        }
        let attachment = attach(&ctx, text(&p, "id"), view, &me, p["lease"].as_str())?;
        publish(&ctx, text(&p, "id"), view)?;
        Ok(json!({"attachment":attachment}))
    })
}
pub fn detach_op(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = comment_ops::clean(p, &["id", "view", "lease"])?;
        let _: pacer_canvas_protocol::CanvasDetachParams = params(p.clone())?;
        let (ctx, me) = comment_ops::identity(ctx)?;
        let db = comments::db(&ctx)?;
        comment_ops::access(&ctx, &db, text(&p, "id"))?;
        if by_lease(&db, text(&p, "id"), text(&p, "lease"))?.is_none() {
            return Ok(json!({"detached":false}));
        }
        let a = held(
            &db,
            text(&p, "id"),
            text(&p, "lease"),
            &me,
            p["view"].as_str(),
        )?;
        let n=db.execute("DELETE FROM canvas_attachments WHERE project_id=? AND view=? AND lease=? AND participant=?",sql![text(&p,"id"),text(&a,"view"),text(&p,"lease"),me]).map_err(internal)?;
        publish(&ctx, text(&p, "id"), text(&a, "view"))?;
        Ok(json!({"detached":n>0}))
    })
}
