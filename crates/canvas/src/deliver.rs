//! Durable batch claims, hand-over and receipt confirmation. Claims expire after ten minutes.
use crate::{
    attach,
    comments::{self, Delivery, text},
    err, internal,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
pub const CLAIM_S: f64 = 600.0;
pub const PICKUP: &str = "The agent has not picked up the comments yet.";
pub const STARTING: &str = "The agent is starting.";
pub const HANDED: &str = "a.project_id=b.project_id AND a.view=b.view AND a.lease=b.handed_to AND (a.task_id IS NULL OR EXISTS(SELECT 1 FROM tasks k WHERE k.id=a.task_id AND (k.state IN ('queued','running') OR k.state='needs_input' AND json_extract(k.record,'$.question') IS NOT NULL AND json_type(k.record,'$.question.answer') IS NULL AND json_extract(k.record,'$.retriedBy') IS NULL AND NOT COALESCE(json_extract(k.record,'$.dismissed'),0)) AND COALESCE(json_extract(k.record,'$.attemptStartedAt'),0)<=b.handed_at))";
pub(crate) fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}
fn batch_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let ids: String = r.get(3)?;
    let ids: Value = serde_json::from_str(&ids).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let mut b = json!({"id":r.get::<_,String>(0)?,"projectId":r.get::<_,String>(1)?,"view":r.get::<_,String>(2)?,"threadIds":ids,"path":r.get::<_,Option<String>>(4)?.unwrap_or_else(||"queued".into()),"target":r.get::<_,Option<String>>(5)?,"state":r.get::<_,String>(6)?,"at":r.get::<_,f64>(8)?,"claimedAt":r.get::<_,Option<f64>>(9)?,"handedTo":r.get::<_,Option<String>>(10)?,"handedAt":r.get::<_,Option<f64>>(11)?});
    if let Some(e) = r.get::<_, Option<String>>(7)? {
        b["error"] = e.into();
    }
    Ok(b)
}
const COLS: &str =
    "id,project_id,view,thread_ids,path,target,state,error,at,claimed_at,handed_to,handed_at";
fn batches(db: &Connection, project: Option<&str>) -> Result<Vec<Value>, CoreError> {
    db.prepare(&format!("SELECT {COLS} FROM canvas_batches WHERE state='queued' AND (?1 IS NULL OR project_id=?1) ORDER BY at,id")).map_err(internal)?.query_map([project],batch_row).map_err(internal)?.collect::<Result<_,_>>().map_err(internal)
}
fn claim(db: &Connection, now: f64, id: &str) -> Result<Option<Value>, CoreError> {
    db.query_row(&format!("UPDATE canvas_batches SET claimed_at=? WHERE id=? AND state='queued' AND (claimed_at IS NULL OR claimed_at<=?) RETURNING {COLS}"),params![now,id,now-CLAIM_S],batch_row).optional().map_err(internal)
}
fn release(db: &Connection, id: &str) -> Result<(), CoreError> {
    db.execute(
        "UPDATE canvas_batches SET claimed_at=NULL WHERE id=? AND state='queued'",
        [id],
    )
    .map_err(internal)?;
    Ok(())
}
fn live(db: &Connection, id: &str) -> Result<Vec<String>, CoreError> {
    db.prepare("SELECT id FROM canvas_threads WHERE batch_id=? AND delivery='queued' AND state<>'resolved' ORDER BY rowid").map_err(internal)?.query_map([id],|r|r.get(0)).map_err(internal)?.collect::<Result<_,_>>().map_err(internal)
}
fn task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
    let raw: Option<String> = db
        .query_row("SELECT record FROM tasks WHERE id=?", [id], |r| r.get(0))
        .optional()
        .map_err(internal)?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(internal))
        .transpose()
}
fn message(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
    if !db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='messages')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(internal)?
    {
        return Ok(None);
    }
    db.query_row("SELECT id,recipient,status,turn_id,delivered_at,created_at,body,fingerprint,kind FROM messages WHERE sender='human' AND request_id=?",[format!("canvas:{id}")],|r|Ok(json!({"id":r.get::<_,String>(0)?,"to":r.get::<_,String>(1)?,"status":r.get::<_,String>(2)?,"turnId":r.get::<_,Option<String>>(3)?,"deliveredAt":r.get::<_,Option<f64>>(4)?,"createdAt":r.get::<_,f64>(5)?,"body":r.get::<_,String>(6)?,"fingerprint":r.get::<_,Option<String>>(7)?,"kind":r.get::<_,String>(8)?}))).optional().map_err(internal)
}
fn turn_pending(db: &Connection, now: f64, t: &Value) -> Result<bool, CoreError> {
    if t["pendingTurn"].is_null()
        || pacer_messaging_ops::msg_ops::is_closed(t)
        || t["stopPending"] == true
        || !matches!(t["state"].as_str(), Some("queued" | "running"))
    {
        return Ok(false);
    }
    if t["state"] == "queued"
        && t["queue"].is_null()
        && !t["runnerPid"].as_u64().is_some_and(|pid| {
            pid > 0
                && i32::try_from(pid).ok().is_some_and(|pid| {
                    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
                })
        })
        && now - t["pendingTurn"]["at"].as_f64().unwrap_or(0.0) >= 120.0
    {
        return Ok(false);
    }
    db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM messages WHERE turn_id=?)",
        [text(&t["pendingTurn"], "id")],
        |r| r.get(0),
    )
    .map_err(internal)
}
fn on_way(db: &Connection, now: f64, batch: &str) -> Result<Option<&'static str>, CoreError> {
    let Some(m) = message(db, batch)? else {
        return Ok(None);
    };
    let Some(id) = text(&m, "to").strip_prefix("task:") else {
        return Ok(None);
    };
    let t = task(db, id)?.unwrap_or(Value::Null);
    if m["status"] == "pending" {
        return Ok(turn_pending(db, now, &t)?.then_some("starting"));
    }
    if m["status"] != "delivered"
        || comments::taken(db, batch, None)?
        || now - m["deliveredAt"].as_f64().unwrap_or(0.0) >= 120.0
    {
        return Ok(None);
    }
    let turn: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM msg_turns WHERE id=?)",
            [m["turnId"].as_str()],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok((!t.is_null() && !pacer_messaging_ops::msg_ops::is_closed(&t) && !turn).then_some("typing"))
}
fn handed(db: &Connection, id: &str) -> Result<Option<String>, CoreError> {
    db.query_row(&format!("SELECT a.participant FROM canvas_batches b JOIN canvas_attachments a ON {HANDED} WHERE b.id=?"),[id],|r|r.get(0)).optional().map_err(internal)
}
// Callers already in a batch transaction reuse it; delivery's asynchronous path
// needs the same IMMEDIATE boundary around receipt check and withdrawal.
fn retract(db: &Connection, now: f64, id: &str) -> Result<bool, CoreError> {
    if !db.is_autocommit() {
        return retract_locked(db, now, id);
    }
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let result = retract_locked(&tx, now, id)?;
    tx.commit().map_err(internal)?;
    Ok(result)
}
fn retract_locked(db: &Connection, now: f64, id: &str) -> Result<bool, CoreError> {
    if comments::taken(db, id, None)? || on_way(db, now, id)?.is_some() {
        return Ok(false);
    }
    if let Some(m) = message(db, id)?
        && m["status"] == "pending"
    {
        db.execute("UPDATE messages SET status='read',read_at=?,request_id=NULL WHERE id=? AND status='pending'",params![now,text(&m,"id")]).map_err(internal)?;
    }
    Ok(true)
}
fn trim(db: &Connection, now: f64, b: &Value) -> Result<Vec<String>, CoreError> {
    let id = text(b, "id");
    if on_way(db, now, id)?.is_some() {
        return live(db, id);
    }
    let resolved=db.prepare("SELECT id FROM canvas_threads WHERE batch_id=? AND delivery='queued' AND state='resolved'").map_err(internal)?.query_map([id],|r|r.get::<_,String>(0)).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
    comments::set_delivery(db, now, &resolved, "draft", Default::default())?;
    let keep = live(db, id)?;
    if keep.len() != strings(&b["threadIds"]).len() {
        for t in strings(&b["threadIds"])
            .iter()
            .filter(|t| !keep.contains(t))
        {
            comments::mark_received(db, t, None)?;
            db.execute(
                "UPDATE canvas_comments SET batch_id=NULL WHERE batch_id=? AND thread_id=?",
                params![id, t],
            )
            .map_err(internal)?;
        }
        retract(db, now, id)?;
        db.execute(
            "UPDATE canvas_batches SET thread_ids=? WHERE id=?",
            params![json!(keep).to_string(), id],
        )
        .map_err(internal)?;
    }
    if keep.is_empty() {
        db.execute(
            "UPDATE canvas_batches SET state='superseded',claimed_at=NULL WHERE id=?",
            [id],
        )
        .map_err(internal)?;
    }
    Ok(keep)
}
fn settle(
    db: &Connection,
    now: f64,
    b: &Value,
    path: &str,
    target: Option<&str>,
    error: Option<&str>,
) -> Result<Value, CoreError> {
    let delivered = path != "queued";
    let id = text(b, "id");
    if db.execute("UPDATE canvas_batches SET path=?,target=?,error=?,state=?,delivered_at=?,claimed_at=NULL WHERE id=? AND state='queued'",params![path,target,error.map(|e|if e==STARTING{PICKUP}else{e}),if delivered{"delivered"}else{"queued"},delivered.then_some(now),id]).map_err(internal)?>0 && delivered {
        db.execute("UPDATE canvas_comments SET delivered=1 WHERE batch_id=? AND thread_id IN (SELECT value FROM json_each(?))",params![id,b["threadIds"].to_string()]).map_err(internal)?;
        comments::set_delivery(db,now,&strings(&b["threadIds"]),"delivered",Delivery{from:Some("queued"),of_batch:Some(id),sent_to:target,..Default::default()})?;
    }
    let mut out = json!({"id":id,"projectId":b["projectId"],"view":b["view"],"threadIds":b["threadIds"],"path":path,"target":target,"at":b["at"]});
    if let Some(e) = error {
        out["error"] = e.into();
    }
    Ok(out)
}
fn settle_taken(db: &Connection, now: f64, b: &Value) -> Result<bool, CoreError> {
    let id = text(b, "id");
    if !comments::taken(db, id, None)? {
        return Ok(false);
    }
    if let Some(m) = message(db, id)? {
        settle(
            db,
            now,
            b,
            if text(&m, "to").starts_with("task:") {
                "resume"
            } else {
                "session"
            },
            m["to"].as_str(),
            None,
        )?;
    }
    Ok(true)
}
pub fn take(ctx: &Ctx, a: &Value) -> Result<Vec<Value>, CoreError> {
    let mut db = comments::db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let project = text(a, "projectId");
    let view = text(a, "view");
    let lease = text(a, "lease");
    if attach::of(&tx, project, view)?.is_none_or(|cur| cur["lease"] != lease) {
        return Err(err(
            Code::NotAllowed,
            "You are not attached under this lease.",
        ));
    }
    let mut ids = Vec::new();
    for b in batches(&tx, Some(project))?
        .into_iter()
        .filter(|b| b["view"] == view)
    {
        let Some(b) = claim(&tx, ctx.now, text(&b, "id"))? else {
            continue;
        };
        let id = text(&b, "id");
        if settle_taken(&tx, ctx.now, &b)? {
            continue;
        }
        let keep = trim(&tx, ctx.now, &b)?;
        if keep.is_empty() || !retract(&tx, ctx.now, id)? {
            release(&tx, id)?;
            continue;
        }
        let first = handed(&tx, id)?.is_none();
        tx.execute("UPDATE canvas_batches SET target=?,error=?,handed_at=COALESCE(?,handed_at),handed_to=?,claimed_at=NULL WHERE id=?",params![text(a,"participant"),PICKUP,first.then_some(ctx.now),lease,id]).map_err(internal)?;
        ids.extend(keep);
    }
    let out = ids
        .iter()
        .map(|id| comments::load(&tx, id))
        .collect::<Result<Vec<_>, _>>()?;
    tx.commit().map_err(internal)?;
    crate::comment_events::publish(ctx, None)?;
    Ok(out)
}
pub fn hand_over(db: &Connection, threads: &[Value]) -> Result<Option<String>, CoreError> {
    let mut ids = Vec::new();
    for t in threads {
        let id: Option<String> = db
            .query_row(
                "SELECT batch_id FROM canvas_threads WHERE id=?",
                [text(t, "id")],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .flatten();
        if let Some(id) = id
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    Ok((!ids.is_empty()).then(|| ids.join(".")))
}
pub fn confirm(
    ctx: &Ctx,
    a: &Value,
    hand: Option<&str>,
    threads: &[String],
) -> Result<Vec<String>, CoreError> {
    let mut db = comments::db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let project = text(a, "projectId");
    let view = text(a, "view");
    let lease = text(a, "lease");
    if attach::of(&tx, project, view)?.is_none_or(|cur| cur["lease"] != lease) {
        return Ok(Vec::new());
    }
    let named = hand
        .map(|s| s.split('.').collect::<Vec<_>>())
        .unwrap_or_default();
    let mut changed = Vec::new();
    for b in batches(&tx, Some(project))?
        .into_iter()
        .filter(|b| b["view"] == view && b["handedTo"] == lease)
    {
        if settle_taken(&tx, ctx.now, &b)? {
            continue;
        }
        let keep = trim(&tx, ctx.now, &b)?;
        let id = text(&b, "id");
        let got = keep
            .iter()
            .filter(|t| named.contains(&id) || threads.contains(t))
            .cloned()
            .collect::<Vec<_>>();
        if got.is_empty() {
            continue;
        }
        retract(&tx, ctx.now, id)?;
        let rest = keep
            .into_iter()
            .filter(|t| !got.contains(t))
            .collect::<Vec<_>>();
        if rest.is_empty() {
            tx.execute("UPDATE canvas_batches SET path='session',target=?,error=NULL,state='delivered',delivered_at=?,claimed_at=NULL WHERE id=?",params![text(a,"participant"),ctx.now,id]).map_err(internal)?;
        } else {
            tx.execute(
                "UPDATE canvas_batches SET thread_ids=? WHERE id=?",
                params![json!(rest).to_string(), id],
            )
            .map_err(internal)?;
        }
        changed.extend(comments::set_delivery(
            &tx,
            ctx.now,
            &got,
            "delivered",
            Delivery {
                from: Some("queued"),
                of_batch: Some(id),
                sent_to: Some(text(a, "participant")),
                ..Default::default()
            },
        )?);
    }
    comments::set_delivery(
        &tx,
        ctx.now,
        &changed,
        "read",
        Delivery {
            from: Some("delivered"),
            ..Default::default()
        },
    )?;
    tx.commit().map_err(internal)?;
    crate::comment_events::publish(ctx, None)?;
    Ok(changed)
}

/// External effects run after committing the batch claim, never under a canvas transaction.
pub trait Effects: Send {
    fn lane_available(&self, task: &Value) -> bool {
        pacer_task_ops::task_send_ops::direct_input_available(task)
    }
    fn lane<'a>(
        &'a mut self,
        ctx: &'a Ctx,
        task: &'a Value,
        body: String,
    ) -> pacer_foundation::api::OpFuture<'a> {
        Box::pin(async move {
            pacer_task_ops::task_send_ops::task_send(
                ctx,
                json!({"id":task["id"],"text":body,"expect_rev":task["rev"]}),
                "canvas".into(),
                &mut pacer_task_ops::task_send_ops::NativeBridge { ctx: ctx.clone() },
            )
            .await
        })
    }
    fn message<'a>(&'a mut self, ctx: &'a Ctx, input: Value)
    -> pacer_foundation::api::OpFuture<'a>;
    fn delegate<'a>(
        &'a mut self,
        ctx: &'a Ctx,
        input: Value,
    ) -> pacer_foundation::api::OpFuture<'a>;
    fn may_start(&self) -> bool;
}
fn sendable(t: &Value, take_over: bool) -> bool {
    t["state"] != "resolved" && (t["delivery"] == "draft" || take_over && t["delivery"] == "queued")
}
fn in_flight(b: &Value, now: f64) -> bool {
    b["claimedAt"].as_f64().is_some_and(|at| now - at < CLAIM_S)
}
fn open_batch(
    ctx: &Ctx,
    project: &str,
    view: &str,
    ids: &[String],
    take_over: bool,
) -> Result<Value, CoreError> {
    let mut db = comments::db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    for b in batches(&tx, Some(project))? {
        if !in_flight(&b, ctx.now) {
            settle_taken(&tx, ctx.now, &b)?;
        }
    }
    let all = comments::list(&tx, project)?;
    let mut found = Vec::new();
    for id in ids {
        let t = all
            .iter()
            .find(|t| t["id"] == *id)
            .ok_or_else(|| err(Code::NotFound, format!("unknown comment thread {id}")))?;
        if t["anchor"]["view"] != view {
            return Err(crate::invalid(format!(
                "comment thread {id} is on view {}, not {view}",
                text(&t["anchor"], "view")
            )));
        }
        if sendable(t, take_over) && !found.contains(id) {
            found.push(id.clone());
        }
    }
    if found.is_empty() {
        return Err(err(
            Code::Conflict,
            "these comments were already sent or resolved",
        ));
    }
    let open = batches(&tx, Some(project))?;
    for b in &open {
        let intersects = live(&tx, text(b, "id"))?.iter().any(|t| found.contains(t));
        if !intersects {
            continue;
        }
        if in_flight(b, ctx.now) {
            return Err(err(Code::Conflict, "these comments are being sent now"));
        }
        if take_over {
            let id = text(b, "id");
            if comments::taken(&tx, id, None)? {
                return Err(err(Code::Conflict, "The agent has these comments."));
            }
            if let Some(way) = on_way(&tx, ctx.now, id)? {
                return Err(err(
                    Code::Conflict,
                    if way == "starting" {
                        "The agent is starting with these comments. Stop its task first to send them to a new one."
                    } else {
                        "The agent is getting these comments now."
                    },
                ));
            }
            if handed(&tx, id)?.is_some()
                && let Some(a) = attach::of(&tx, project, text(b, "view"))?
            {
                if a["taskId"].is_string() {
                    return Err(err(
                        Code::Conflict,
                        "The agent has these comments. Stop its task first to send them to a new one.",
                    ));
                }
                if !attach::stale(&a, ctx.now) {
                    return Err(err(
                        Code::Conflict,
                        "The agent just took these comments. Give it a minute before sending them to a new one.",
                    ));
                }
            }
        }
    }
    if !take_over {
        for b in &open {
            let id = text(b, "id");
            if b["view"] == view
                && b["handedTo"].is_string()
                && !in_flight(b, ctx.now)
                && handed(&tx, id)?.is_none()
                && !comments::taken(&tx, id, None)?
                && on_way(&tx, ctx.now, id)?.is_none()
            {
                for id in live(&tx, id)? {
                    if !found.contains(&id) {
                        found.push(id);
                    }
                }
            }
        }
    }
    let id = comments::new_id("cbt");
    tx.execute("INSERT INTO canvas_batches(id,project_id,view,thread_ids,path,sender,state,at,claimed_at) VALUES(?,?,?,?,'queued','human','queued',?,?)",params![id,project,view,json!(found).to_string(),ctx.now,ctx.now]).map_err(internal)?;
    for t in &found {
        comments::mark_received(&tx, t, None)?;
    }
    comments::set_delivery(
        &tx,
        ctx.now,
        &found,
        "queued",
        Delivery {
            batch: Some(&id),
            ..Default::default()
        },
    )?;
    for b in open {
        if !in_flight(&b, ctx.now) {
            trim(&tx, ctx.now, &b)?;
        }
    }
    let b = json!({"id":id,"projectId":project,"view":view,"threadIds":found,"path":"queued","target":null,"at":ctx.now});
    tx.commit().map_err(internal)?;
    Ok(b)
}
fn task_gone(t: &Value) -> bool {
    if t.is_null() || pacer_messaging_ops::msg_ops::is_closed(t) {
        return true;
    }
    let work = t["worktree"].as_str().or_else(|| t["run"]["cwd"].as_str());
    !matches!(t["state"].as_str(), Some("queued" | "running"))
        && work.is_some_and(|w| !std::path::Path::new(w).exists())
}
fn follow(ctx: &Ctx, project: &str, view: &str, id: &str, replace: bool) -> Result<(), CoreError> {
    let db = comments::db(ctx)?;
    if let Some(a) = attach::of(&db, project, view)? {
        if !replace {
            if let Some(task_id) = a["taskId"].as_str() {
                if !task_gone(&task(&db, task_id)?.unwrap_or(Value::Null)) {
                    return Ok(());
                }
            } else if !attach::stale(&a, ctx.now) {
                return Ok(());
            }
        }
        db.execute(
            "DELETE FROM canvas_attachments WHERE project_id=? AND view=? AND lease=?",
            params![project, view, text(&a, "lease")],
        )
        .map_err(internal)?;
    }
    // A task's own attach can replace this immediately, obtaining the lease itself.
    attach::attach(
        &Ctx {
            now: ctx.now - attach::STALE_S,
            ..ctx.clone()
        },
        project,
        view,
        &format!("task:{id}"),
        None,
    )?;
    Ok(())
}
enum Route {
    Queued(Option<String>, String),
    Session(String),
    Task(Value),
    Gone,
}
fn choose(ctx: &Ctx, project: &str, view: &str) -> Result<Route, CoreError> {
    let db = comments::db(ctx)?;
    let a = attach::of(&db, project, view)?;
    let named = if let Some(a) = &a {
        a["taskId"].as_str()
    } else {
        view.strip_prefix("task:")
    };
    if let Some(named) = named {
        let mut id = named.to_owned();
        let mut seen = std::collections::HashSet::new();
        seen.insert(id.clone());
        loop {
            let Some(next) =
                task(&db, &id)?.and_then(|t| t["retriedBy"].as_str().map(str::to_owned))
            else {
                break;
            };
            if !seen.insert(next.clone()) || task(&db, &next)?.is_none() {
                break;
            }
            id = next;
        }
        let waiting = attach::list(&db, project)?
            .iter()
            .any(|a| a["taskId"] == id && attach::is_waiting(a, ctx.now));
        if a.as_ref().is_none_or(|a| a["taskId"] != id) && (id != named || waiting) {
            follow(ctx, project, view, &id, true)?;
        }
        let t = task(&db, &id)?.unwrap_or(Value::Null);
        let to = format!("task:{id}");
        if task_gone(&t) {
            return Ok(Route::Gone);
        }
        if pacer_store::awaits_answer(&t) {
            return Ok(Route::Queued(
                Some(to),
                "The task is waiting for an answer to its question.".into(),
            ));
        }
        if waiting {
            return Ok(Route::Queued(Some(to), PICKUP.into()));
        }
        return Ok(Route::Task(t));
    }
    let Some(a) = a else {
        return Ok(Route::Queued(None, "No agent is attached.".into()));
    };
    let me = text(&a, "participant");
    if ["external:claude-code:", "external:codex:"]
        .iter()
        .any(|p| me.strip_prefix(p).is_some_and(|s| !s.is_empty()))
    {
        return Ok(Route::Session(me.into()));
    }
    Ok(Route::Queued(
        Some(me.into()),
        if attach::is_waiting(&a, ctx.now) {
            PICKUP
        } else {
            "The attached agent is not waiting for comments."
        }
        .into(),
    ))
}
struct Outcome {
    path: &'static str,
    target: Option<String>,
    error: Option<String>,
}
impl Outcome {
    fn queued(target: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            path: "queued",
            target,
            error: Some(reason.into()),
        }
    }
    fn delivered(path: &'static str, target: String) -> Self {
        Self {
            path,
            target: Some(target),
            error: None,
        }
    }
}
fn threads(db: &Connection, b: &Value) -> Result<Vec<Value>, CoreError> {
    let ids = strings(&b["threadIds"]);
    Ok(comments::list(db, text(b, "projectId"))?
        .into_iter()
        .filter(|t| ids.contains(&text(t, "id").to_owned()))
        .collect())
}
async fn start_task(
    ctx: &Ctx,
    p: &Value,
    b: &Value,
    ts: &[Value],
    effects: &mut dyn Effects,
) -> Result<Outcome, CoreError> {
    if !effects.may_start() {
        return Ok(Outcome::queued(
            None,
            "The attached task is closed. Send these comments to a new agent.",
        ));
    }
    let result = effects
        .delegate(ctx, crate::delivery_text::new_task(p, b, ts))
        .await?;
    let id = result["task_id"]
        .as_str()
        .ok_or_else(|| internal("task.delegate returned no task_id"))?
        .to_owned();
    // Once the task exists, failures here must never send the comments to another task.
    let bookkeeping = || -> Result<(), CoreError> {
        let mut tasks = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        if tasks.read(&id).map_err(internal)?.is_some() {
            tasks
                .update_current(&id, ctx.now, |t| {
                    t["canvas"] = json!({"projectId":p["id"],"view":b["view"],"batchId":b["id"]});
                    Ok(())
                })
                .map_err(internal)?;
        }
        for view in [format!("task:{id}"), text(b, "view").into()] {
            follow(ctx, text(p, "id"), &view, &id, false)?;
            attach::publish(ctx, text(p, "id"), &view)?;
        }
        Ok(())
    };
    if let Err(e) = bookkeeping() {
        eprintln!("canvas delivered task bookkeeping: {}", e.message);
    }
    Ok(Outcome::delivered("new_task", format!("task:{id}")))
}
async fn try_deliver(
    ctx: &Ctx,
    p: &Value,
    b: &Value,
    ts: &[Value],
    effects: &mut dyn Effects,
) -> Result<Outcome, CoreError> {
    let db = comments::db(ctx)?;
    let id = text(b, "id");
    let prior = message(&db, id)?;
    if comments::taken(&db, id, None)?
        && let Some(m) = &prior
    {
        return Ok(Outcome::delivered(
            if text(m, "to").starts_with("task:") {
                "resume"
            } else {
                "session"
            },
            text(m, "to").into(),
        ));
    }
    let route = choose(ctx, text(p, "id"), text(b, "view"))?;
    if matches!(route, Route::Gone) {
        db.execute(
            "UPDATE canvas_batches SET handed_to=NULL,handed_at=NULL WHERE id=?",
            [id],
        )
        .map_err(internal)?;
    }
    if let Some(to) = handed(&db, id)? {
        return Ok(Outcome::queued(Some(to), PICKUP));
    }
    let to = match &route {
        Route::Queued(to, _) => to.clone(),
        Route::Session(to) => Some(to.clone()),
        Route::Task(t) => Some(format!("task:{}", text(t, "id"))),
        Route::Gone => None,
    };
    let moved = prior.as_ref().is_some_and(|m| {
        m["fingerprint"].as_str().is_some_and(|fp| {
            fp != pacer_store::messages::fingerprint(
                text(m, "to"),
                text(m, "kind"),
                text(m, "body"),
            )
        })
    });
    if let Some(prior) = &prior
        && (matches!(route, Route::Gone | Route::Queued(..))
            || prior["to"].as_str() != to.as_deref()
            || moved)
        && !retract(&db, ctx.now, id)?
    {
        return Ok(Outcome::queued(
            prior["to"].as_str().map(str::to_owned),
            STARTING,
        ));
    }
    match route {
        Route::Gone => return start_task(ctx, p, b, ts, effects).await,
        Route::Queued(to, error) => return Ok(Outcome::queued(to, error)),
        _ => {}
    }
    let to = to.ok_or_else(|| internal("missing recipient"))?;
    let kept = prior.filter(|m| m["to"] == to && !moved);
    let task = if let Route::Task(t) = &route {
        Some(t)
    } else {
        None
    };
    if let (Some(t), Some(m)) = (task, &kept)
        && !effects.lane_available(t)
        && m["status"] == "pending"
        && !matches!(t["state"].as_str(), Some("queued" | "running"))
    {
        let spent:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM msg_turns WHERE task_id=? AND started_at>=? AND id NOT LIKE '%#live.%')",params![text(t,"id"),m["createdAt"].as_f64()],|r|r.get(0)).map_err(internal)?;
        if spent {
            return Ok(Outcome::queued(Some(to), PICKUP));
        }
    }
    let body = kept
        .as_ref()
        .map(|m| text(m, "body").to_owned())
        .unwrap_or_else(|| {
            if task.is_some() {
                crate::delivery_text::batch_message(p, ts)
            } else {
                crate::delivery_text::session_message(p, ts)
            }
        });
    if let Some(t) = task
        && effects.lane_available(t)
        && kept.is_none()
    {
        match effects.lane(ctx, t, body.clone()).await {
            Ok(_) => return Ok(Outcome::delivered("lane", to)),
            Err(e) if matches!(e.code, Code::Conflict | Code::Unavailable) => {}
            Err(e) => return Err(e),
        }
    }
    // Messaging remains the fallback when the terminal is busy or unavailable.
    let sent = effects
        .message(
            ctx,
            json!({"to":to,"body":body,"request_id":format!("canvas:{id}")}),
        )
        .await;
    let sent = match sent {
        Ok(s) if s["delivery"] != "closed" => s,
        Ok(_) => {
            if retract(&db, ctx.now, id)? {
                return start_task(ctx, p, b, ts, effects).await;
            }
            return Ok(Outcome::queued(Some(to), PICKUP));
        }
        Err(e)
            if e.code == Code::Conflict
                && e.data
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str)
                    .is_some_and(|r| {
                        ["msg_worktree_unavailable", "msg_node_closed"].contains(&r)
                    }) =>
        {
            if retract(&db, ctx.now, id)? {
                return start_task(ctx, p, b, ts, effects).await;
            }
            return Ok(Outcome::queued(Some(to), PICKUP));
        }
        Err(e) => return Err(e),
    };
    if comments::taken(&db, id, None)? {
        return Ok(Outcome::delivered(
            if task.is_some() { "resume" } else { "session" },
            to,
        ));
    }
    let reason = sent["hold"]["reason"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| match text(&sent, "delivery") {
            "turn_started" | "queued" | "pull" | "live" => {
                if task.is_some_and(|t| turn_pending(&db, ctx.now, t).unwrap_or(false)) {
                    STARTING.into()
                } else {
                    PICKUP.into()
                }
            }
            "held" => "The message is held.".into(),
            "cap" => "The task reached its limit of message turns.".into(),
            "live_unavailable" => "The task's live session is not available.".into(),
            "no_session" => "The task's agent session cannot be resumed.".into(),
            other => format!("Not delivered ({other})."),
        });
    Ok(Outcome::queued(Some(to), reason))
}
async fn attempt(
    ctx: &Ctx,
    p: &Value,
    b: &Value,
    effects: &mut dyn Effects,
    new: bool,
) -> Result<Value, CoreError> {
    let ts = threads(&comments::db(ctx)?, b)?;
    let result = if new {
        start_task(ctx, p, b, &ts, effects).await
    } else {
        try_deliver(ctx, p, b, &ts, effects).await
    };
    let out = result.unwrap_or_else(|e| {
        Outcome::queued(
            b["target"].as_str().map(str::to_owned),
            crate::delivery_text::line(&e.message, 300),
        )
    });
    let mut db = comments::db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let result = settle(
        &tx,
        ctx.now,
        b,
        out.path,
        out.target.as_deref(),
        out.error.as_deref(),
    )?;
    tx.commit().map_err(internal)?;
    crate::comment_events::publish(ctx, None)?;
    Ok(result)
}
pub async fn send_with(
    ctx: &Ctx,
    project: &str,
    view: Option<&str>,
    ids: &[String],
    new: bool,
    effects: &mut dyn Effects,
) -> Result<Vec<Value>, CoreError> {
    let db = comments::db(ctx)?;
    let p = crate::store::project(&db, project)?;
    let all = comments::list(&db, project)?;
    for id in ids {
        if !all.iter().any(|t| t["id"] == *id) {
            return Err(err(Code::NotFound, format!("unknown comment thread {id}")));
        }
    }
    let chosen = all
        .iter()
        .filter(|t| ids.contains(&text(t, "id").to_owned()) && (view.is_some() || sendable(t, new)))
        .collect::<Vec<_>>();
    let mut views = Vec::new();
    for t in &chosen {
        let v = text(&t["anchor"], "view");
        if !views.contains(&v) {
            views.push(v);
        }
    }
    if new && view.is_none() && views.len() > 1 {
        return Err(crate::invalid(format!(
            "view: these comments are on several views ({}); name the one to start an agent for",
            views.join(", ")
        )));
    }
    let views = if let Some(v) = view { vec![v] } else { views };
    let mut result = Vec::new();
    for v in views {
        let selected = chosen
            .iter()
            .filter(|t| view.is_some() || t["anchor"]["view"] == v)
            .map(|t| text(t, "id").to_owned())
            .collect::<Vec<_>>();
        if selected.is_empty() {
            continue;
        }
        let b = open_batch(ctx, project, v, &selected, new)?;
        result.push(attempt(ctx, &p, &b, effects, new).await?);
    }
    if result.is_empty() {
        return Err(err(
            Code::Conflict,
            "these comments were already sent or resolved",
        ));
    }
    Ok(result)
}
pub async fn tick(ctx: &Ctx, effects: &mut dyn Effects) -> Result<(), CoreError> {
    let db = comments::db(ctx)?;
    let due = batches(&db, None)?;
    for row in due {
        let mut db = comments::db(ctx)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(internal)?;
        let Some(mut b) = claim(&tx, ctx.now, text(&row, "id"))? else {
            continue;
        };
        let id = text(&b, "id").to_owned();
        if settle_taken(&tx, ctx.now, &b)? {
            tx.commit().map_err(internal)?;
            continue;
        }
        if let Some(way) = on_way(&tx, ctx.now, &id)? {
            let m = message(&tx, &id)?.unwrap_or(Value::Null);
            settle(
                &tx,
                ctx.now,
                &b,
                "queued",
                m["to"].as_str(),
                Some(if way == "starting" { STARTING } else { PICKUP }),
            )?;
            tx.commit().map_err(internal)?;
            continue;
        }
        let keep = trim(&tx, ctx.now, &b)?;
        let p = crate::store::project(&tx, text(&b, "projectId"));
        let p = match p {
            Ok(p) => Some(p),
            Err(e) if e.code == Code::NotFound => None,
            Err(e) => return Err(e),
        };
        if p.is_none() {
            retract(&tx, ctx.now, &id)?;
            tx.execute(
                "UPDATE canvas_batches SET state='superseded',claimed_at=NULL WHERE id=?",
                [&id],
            )
            .map_err(internal)?;
        }
        b["threadIds"] = json!(keep);
        tx.commit().map_err(internal)?;
        if let Some(p) = p
            && !keep.is_empty()
        {
            attempt(ctx, &p, &b, effects, false).await?;
        }
    }
    crate::comment_events::publish(ctx, None)
}
