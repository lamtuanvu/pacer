//! Caller authority and view projection for comment operations.
use crate::{
    comments::{self, text},
    err, internal, invalid, project, scan, store,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture, params},
};
use rusqlite::{Connection, OptionalExtension, params as sql};
use serde_json::{Value, json};

pub(crate) fn identity(ctx: &Ctx) -> Result<(Ctx, String), CoreError> {
    let me = pacer_messaging_ops::msg_ops::participant(ctx)?;
    let mut ctx = ctx.clone();
    if ctx
        .env
        .get("PACER_WORK_GRANT")
        .is_some_and(|s| !s.is_empty())
        && let Some(id) = me.strip_prefix("task:")
    {
        ctx.env.insert("PACER_TASK_ID".into(), id.into());
    }
    Ok((ctx, me))
}
pub(crate) struct Access {
    pub view: String,
    pub task: Option<String>,
}
pub(crate) fn access(ctx: &Ctx, db: &Connection, id: &str) -> Result<Access, CoreError> {
    let p = store::project(db, id)?;
    let (_, view, task) = project::access(ctx, &p)?;
    Ok(Access { view, task })
}
pub(crate) fn sent_to(ctx: &Ctx, a: &Access, t: &Value) -> Result<bool, CoreError> {
    let Some(mut id) = a.task.clone() else {
        return Ok(false);
    };
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let mut seen = std::collections::HashSet::new();
    while seen.insert(id.clone()) {
        if t["sentTo"] == format!("task:{id}") {
            return Ok(true);
        }
        let Some(prior) = store
            .read(&id)
            .map_err(internal)?
            .and_then(|t| t["retryOf"].as_str().map(str::to_owned))
        else {
            break;
        };
        id = prior;
    }
    Ok(false)
}
pub(crate) fn sees(ctx: &Ctx, db: &Connection, a: &Access, t: &Value) -> Result<bool, CoreError> {
    let view = text(&t["anchor"], "view");
    if project::visible(a.task.as_deref(), view) || sent_to(ctx, a, t)? {
        return Ok(true);
    }
    db.query_row("SELECT EXISTS(SELECT 1 FROM canvas_attachments WHERE project_id=? AND view=? AND task_id=?)",sql![text(t,"projectId"),view,a.task],|r|r.get(0)).map_err(internal)
}
pub(crate) fn acts(ctx: &Ctx, db: &Connection, a: &Access, t: &Value) -> Result<(), CoreError> {
    if a.task.is_none() || t["anchor"]["view"] == a.view || sent_to(ctx, a, t)? {
        return Ok(());
    }
    let holder: Option<Option<String>> = db
        .query_row(
            "SELECT task_id FROM canvas_attachments WHERE project_id=? AND view=?",
            sql![text(t, "projectId"), text(&t["anchor"], "view")],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if holder.map_or_else(|| t.get("sentTo").is_some(), |h| h != a.task) {
        return Err(err(
            Code::NotAllowed,
            format!("comment thread {} belongs to another agent", text(t, "id")),
        ));
    }
    Ok(())
}
pub(crate) fn require_thread(
    ctx: &Ctx,
    db: &Connection,
    id: &str,
    me: &str,
) -> Result<(Value, Access), CoreError> {
    let t = comments::load(db, id)?;
    let a = access(ctx, db, text(&t, "projectId"))?;
    if !sees(ctx, db, &a, &t)? || (me != "human" && comments::agent_thread(t.clone()).is_none()) {
        return Err(err(Code::NotFound, format!("unknown comment thread {id}")));
    }
    Ok((t, a))
}
pub(crate) fn person(me: &str, reason: &str) -> Result<(), CoreError> {
    if me != "human" {
        return Err(err(Code::NotAllowed, reason));
    }
    Ok(())
}
pub(crate) fn shown(t: Value, me: &str) -> Option<Value> {
    if me == "human" {
        Some(t)
    } else {
        comments::agent_thread(t)
    }
}
/// Strip unknown fields as z.object does; serde's generated integer bounds need explicit checks.
pub(crate) fn clean(mut p: Value, fields: &[&str]) -> Result<Value, CoreError> {
    if p.is_null() {
        p = json!({});
    }
    let map = p
        .as_object_mut()
        .ok_or_else(|| invalid("params must be an object"))?;
    map.retain(|k, _| fields.contains(&k.as_str()));
    for (key, v) in map.iter() {
        if v.is_null() && key != "confirm" {
            return Err(invalid(format!("{key}: null is not allowed")));
        }
    }
    if p["request_id"]
        .as_str()
        .is_some_and(|s| comments::length(s) > 128)
    {
        return Err(invalid("request_id: too long"));
    }
    for key in ["expect_rev", "limit", "timeout_s"] {
        if let Some(v) = p.get(key) {
            let n = pacer_js_json::js_semantics::safe_u64(v)
                .ok_or_else(|| invalid(format!("{key}: must be a nonnegative safe integer")))?;
            p[key] = n.into();
        }
    }
    Ok(p)
}
fn anchor(mut p: Value) -> Result<Value, CoreError> {
    p["anchor"] = comments::canonical_anchor(p["anchor"].clone())?;
    let _: pacer_canvas_protocol::CanvasCommentAddParams = params(p.clone())?;
    Ok(p)
}
pub fn add(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = anchor(clean(p, &["id", "anchor", "text", "request_id"])?)?;
        let (ctx, me) = identity(ctx)?;
        person(
            &me,
            "Adding a comment to a board is for the person; agents reply on an existing thread.",
        )?;
        let db = comments::db(&ctx)?;
        access(&ctx, &db, text(&p, "id"))?;
        let state = scan::state(&ctx, text(&p, "id"))?;
        let a = &p["anchor"];
        let b = state["boards"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == a["board"] && b["view"] == a["view"])
            .ok_or_else(|| {
                err(
                    Code::NotFound,
                    format!(
                        "unknown board {} in view {}",
                        text(a, "board"),
                        text(a, "view")
                    ),
                )
            })?;
        if b["file"] != a["file"] {
            return Err(invalid(format!(
                "anchor.file: board {} is the file {}",
                text(b, "id"),
                text(b, "file")
            )));
        }
        let t = comments::add(
            &ctx,
            text(&p, "id"),
            a.clone(),
            text(&p, "text"),
            &me,
            p["request_id"].as_str(),
        )?;
        crate::delivery_host::as_written(&ctx, &me, t).await
    })
}
pub fn reply(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = clean(p, &["thread", "text", "request_id", "expect_rev", "lease"])?;
        let _: pacer_canvas_protocol::CanvasCommentReplyParams = params(p.clone())?;
        let (ctx, me) = identity(ctx)?;
        let db = comments::db(&ctx)?;
        let (t, a) = require_thread(&ctx, &db, text(&p, "thread"), &me)?;
        acts(&ctx, &db, &a, &t)?;
        let t = comments::reply(
            &ctx,
            text(&p, "thread"),
            text(&p, "text"),
            &me,
            p["expect_rev"].as_i64(),
            p["request_id"].as_str(),
        )?;
        confirm_seen(
            &ctx,
            text(&t, "projectId"),
            &me,
            p["lease"].as_str(),
            std::slice::from_ref(&t),
        )
        .await?;
        crate::delivery_host::as_written(&ctx, &me, t).await
    })
}
pub fn set_state(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = clean(p, &["thread", "state", "revision", "expect_rev"])?;
        let _: pacer_canvas_protocol::CanvasCommentSetStateParams = params(p.clone())?;
        let (ctx, me) = identity(ctx)?;
        if p["state"] != "addressed" {
            person(
                &me,
                "Resolving or reopening a comment thread is for the person; agents can only mark it addressed.",
            )?;
        }
        let db = comments::db(&ctx)?;
        let (t, a) = require_thread(&ctx, &db, text(&p, "thread"), &me)?;
        acts(&ctx, &db, &a, &t)?;
        if p["state"] != "addressed" && p.get("revision").is_some() {
            return Err(invalid(
                "revision: only an addressed thread names a revision",
            ));
        }
        if p["state"] == "addressed" {
            let hash = p["revision"].as_str().ok_or_else(|| {
                invalid("revision: marking a thread addressed needs the revision that addresses it")
            })?;
            let state = scan::state(&ctx, text(&t, "projectId"))?;
            let mut files = vec![text(&t["anchor"], "file").to_owned()];
            files.extend(
                state["boards"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|b| {
                        b["id"] == t["anchor"]["board"]
                            && project::visible(a.task.as_deref(), text(b, "view"))
                    })
                    .map(|b| text(b, "file").to_owned()),
            );
            let mut known = false;
            for file in files {
                if store::revisions(&db, text(&t, "projectId"), &file, None)?
                    .iter()
                    .any(|r| {
                        r["hash"] == hash && project::visible(a.task.as_deref(), text(r, "view"))
                    })
                {
                    known = true;
                    break;
                }
            }
            if !known {
                return Err(invalid(format!(
                    "revision: not a recorded revision of board {}",
                    text(&t["anchor"], "board")
                )));
            }
        }
        let t = comments::set_state(
            &ctx,
            text(&p, "thread"),
            text(&p, "state"),
            &me,
            p["revision"].as_str(),
            p["expect_rev"].as_i64(),
        )?;
        crate::comment_events::publish(&ctx, Some(&[text(&t, "id").into()]))?;
        Ok(json!({"thread":shown(t,&me)}))
    })
}
pub fn list(ctx: &Ctx, p: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = clean(
            p,
            &[
                "id", "board", "state", "delivery", "after", "limit", "lease",
            ],
        )?;
        let _: pacer_canvas_protocol::CanvasCommentListParams = params(p.clone())?;
        let limit = p["limit"].as_u64().unwrap_or(500) as usize;
        if !(1..=500).contains(&limit) || p.get("limit").is_some_and(|v| v.as_u64().is_none()) {
            return Err(invalid("limit must be an integer between 1 and 500"));
        }
        let (ctx, me) = identity(ctx)?;
        let db = comments::db(&ctx)?;
        let a = access(&ctx, &db, text(&p, "id"))?;
        let mut all = Vec::new();
        for t in comments::list(&db, text(&p, "id"))? {
            if p.get("board").is_some_and(|b| t["anchor"]["board"] != *b)
                || !sees(&ctx, &db, &a, &t)?
            {
                continue;
            }
            if let Some(t) = shown(t, &me) {
                all.push(t);
            }
        }
        if let Some(after) = p["after"].as_str() {
            let pos = all
                .iter()
                .position(|t| t["id"] == after)
                .ok_or_else(|| err(Code::NotFound, format!("unknown comment thread {after}")))?;
            all.drain(..=pos);
        }
        all.retain(|t| {
            ["state", "delivery"]
                .iter()
                .all(|k| p.get(*k).is_none_or(|v| t[*k] == *v))
        });
        let more = all.len() > limit;
        all.truncate(limit);
        let reader = me.starts_with("task:")
            || !crate::wait::holders(&db, text(&p, "id"), p["lease"].as_str(), &me)?.is_empty();
        if reader && !all.is_empty() {
            confirm_seen(&ctx, text(&p, "id"), &me, p["lease"].as_str(), &all).await?;
            for t in &mut all {
                *t = shown(comments::load(&db, text(t, "id"))?, &me)
                    .ok_or_else(|| internal("thread disappeared"))?;
            }
        }
        Ok(json!({"threads":all,"more":more}))
    })
}

async fn confirm_seen(
    ctx: &Ctx,
    project: &str,
    me: &str,
    lease: Option<&str>,
    threads: &[Value],
) -> Result<(), CoreError> {
    let db = comments::db(ctx)?;
    let held = crate::wait::holders(&db, project, lease, me)?;
    let ids = threads
        .iter()
        .map(|t| text(t, "id").to_owned())
        .collect::<Vec<_>>();
    for a in &held {
        crate::deliver::confirm(ctx, a, None, &ids)?;
    }
    let page = threads
        .iter()
        .filter(|t| {
            me.starts_with("task:")
                || held
                    .first()
                    .is_some_and(|a| a["view"] == t["anchor"]["view"])
        })
        .collect::<Vec<_>>();
    let read = page
        .iter()
        .filter(|t| t["sentTo"] == me && t["delivery"] == "delivered")
        .map(|t| text(t, "id").to_owned())
        .collect::<Vec<_>>();
    let messages = read_receipts(ctx, project, me, &page, &read)?;
    if !messages.is_empty() {
        let mut bridge = pacer_message_turns::NativeBridge { ctx: ctx.clone() };
        pacer_messaging_ops::msg_writes::call(
            ctx,
            "msg.read",
            json!({"ids":messages}),
            &mut bridge,
        )
        .await?;
    }
    crate::comment_events::publish(ctx, Some(&ids))?;
    Ok(())
}

fn read_receipts(
    ctx: &Ctx,
    project: &str,
    me: &str,
    page: &[&Value],
    read: &[String],
) -> Result<Vec<String>, CoreError> {
    let mut db = comments::db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    comments::set_delivery(
        &tx,
        ctx.now,
        read,
        "read",
        comments::Delivery {
            from: Some("delivered"),
            ..Default::default()
        },
    )?;
    let batches=tx.prepare("SELECT id,thread_ids FROM canvas_batches WHERE project_id=? AND target=? AND state IN ('queued','delivered')").map_err(internal)?.query_map(sql![project,me],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
    let seen = page.iter().map(|t| text(t, "id")).collect::<Vec<_>>();
    let mut messages = Vec::new();
    let has_messages: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='messages')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if has_messages {
        for (id, raw) in batches {
            let tids: Vec<String> = serde_json::from_str(&raw).map_err(internal)?;
            if tids.iter().all(|t|seen.contains(&t.as_str())) && let Some(mid)=tx.query_row("SELECT id FROM messages WHERE sender='human' AND request_id=? AND recipient=? AND status<>'read'",sql![format!("canvas:{id}"),me],|r|r.get::<_,String>(0)).optional().map_err(internal)? {messages.push(mid);}
        }
    }
    tx.commit().map_err(internal)?;
    Ok(messages)
}
