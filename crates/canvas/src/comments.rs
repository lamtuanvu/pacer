//! Durable threads and per-comment receipts. Phase-two timestamps are seconds.
use crate::{err, internal, invalid, store};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub const COMMENT_TEXT_LIMIT: usize = 4000;
pub const THREAD_COMMENT_LIMIT: usize = 100;
pub const THREAD_TEXT_LIMIT: usize = 64_000;
pub const PROJECT_THREAD_LIMIT: i64 = 2000;
pub fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    format!(
        "{prefix}_{}",
        (0..10)
            .map(|_| ALPHABET[(rand::random::<u8>() % 32) as usize] as char)
            .collect::<String>()
    )
}
/// Also works over an existing TypeScript database: never replaces its schema.
pub fn db(ctx: &Ctx) -> Result<Connection, CoreError> {
    let db = store::db(ctx)?;
    db.execute_batch(include_str!("comments.sql"))
        .map_err(internal)?;
    Ok(db)
}
pub(crate) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
pub(crate) fn length(s: &str) -> usize {
    s.encode_utf16().count()
}
fn check_text(s: &str) -> Result<(), CoreError> {
    if pacer_js_json::js_semantics::trim(s).is_empty() {
        return Err(invalid("a comment needs text"));
    }
    if length(s) > COMMENT_TEXT_LIMIT {
        return Err(invalid("a comment is limited to 4000 characters"));
    }
    Ok(())
}
pub(crate) fn canonical_anchor(raw: Value) -> Result<Value, CoreError> {
    let map = raw
        .as_object()
        .ok_or_else(|| invalid("anchor must be an object"))?;
    let mut anchor = json!({});
    for key in [
        "board", "view", "file", "selector", "text", "relX", "relY", "boardX", "boardY",
    ] {
        if let Some(value) = map.get(key) {
            if value.is_null() {
                return Err(invalid(format!("anchor.{key}: null is not allowed")));
            }
            anchor[key] = value.clone();
        }
    }
    let _: pacer_canvas_protocol::CanvasCommentAddParamsAnchor =
        pacer_foundation::api::params(anchor.clone())?;
    for (key, max) in [
        ("board", 64),
        ("view", 160),
        ("file", 1024),
        ("selector", 512),
        ("text", 200),
    ] {
        if length(text(&anchor, key)) > max {
            return Err(invalid(format!("anchor.{key}: too long")));
        }
    }
    for key in ["relX", "relY"] {
        if anchor
            .get(key)
            .is_some_and(|v| v.as_f64().is_none_or(|n| !(0.0..=1.0).contains(&n)))
        {
            return Err(invalid(format!("anchor.{key}: must be between 0 and 1")));
        }
    }
    Ok(anchor)
}
fn check_author(author: &str) -> Result<(), CoreError> {
    if author.is_empty() {
        Err(invalid("a comment needs an author"))
    } else {
        Ok(())
    }
}
pub fn load(db: &Connection, id: &str) -> Result<Value, CoreError> {
    let mut thread = db.query_row("SELECT project_id,anchor,state,delivery,addressed_by,addressed_revision,sent_to,rev,created_at,updated_at FROM canvas_threads WHERE id=?",[id],|r| {
        let mut v = json!({"id":id,"projectId":r.get::<_,String>(0)?,"anchor":serde_json::from_str::<Value>(&r.get::<_,String>(1)?).map_err(|e|rusqlite::Error::FromSqlConversionFailure(1,rusqlite::types::Type::Text,Box::new(e)))?,"state":r.get::<_,String>(2)?,"delivery":r.get::<_,String>(3)?,"rev":r.get::<_,i64>(7)?,"createdAt":r.get::<_,f64>(8)?,"updatedAt":r.get::<_,f64>(9)?});
        for (i,k) in [(4,"addressedBy"),(5,"addressedRevision"),(6,"sentTo")] { if let Some(s) = r.get::<_,Option<String>>(i)? { v[k] = s.into(); } }
        Ok(v)
    }).optional().map_err(internal)?.ok_or_else(||err(Code::NotFound,format!("unknown comment thread {id}")))?;
    let comments = db.prepare("SELECT id,author,text,at,revision,sent,delivered FROM canvas_comments WHERE thread_id=? ORDER BY seq").map_err(internal)?.query_map([id], |r| {
        let author:String = r.get(1)?;
        let mut v=json!({"id":r.get::<_,String>(0)?,"threadId":id,"author":author,"text":r.get::<_,String>(2)?,"at":r.get::<_,f64>(3)?});
        if let Some(revision)=r.get::<_,Option<String>>(4)? { v["revision"]=revision.into(); }
        if author=="human" && r.get::<_,i64>(6)?==0 { v[if r.get::<_,i64>(5)?==0 {"unsent"} else {"undelivered"}]=true.into(); }
        Ok(v)
    }).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
    thread["comments"] = json!(comments);
    Ok(thread)
}
pub fn list(db: &Connection, project: &str) -> Result<Vec<Value>, CoreError> {
    let ids = db
        .prepare("SELECT id FROM canvas_threads WHERE project_id=? ORDER BY rowid")
        .map_err(internal)?
        .query_map([project], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    ids.iter().map(|id| load(db, id)).collect()
}
/// Draft human text never leaves the person, including in entity events.
pub fn agent_thread(mut thread: Value) -> Option<Value> {
    let comments = thread["comments"].as_array_mut()?;
    let before = comments.len();
    comments.retain(|c| c["unsent"] != true);
    if before != comments.len() && !comments.iter().any(|c| c["author"] == "human") {
        None
    } else {
        Some(thread)
    }
}
fn expect(thread: &Value, rev: Option<i64>) -> Result<(), CoreError> {
    if rev.is_some_and(|rev| thread["rev"] != rev) {
        return Err(err(
            Code::Conflict,
            format!(
                "comment thread {} is at revision {}, not {}",
                text(thread, "id"),
                thread["rev"],
                rev.unwrap_or_default()
            ),
        ));
    }
    Ok(())
}
fn insert(
    db: &Connection,
    id: &str,
    author: &str,
    body: &str,
    now: f64,
    request: Option<&str>,
) -> Result<(), CoreError> {
    db.execute("INSERT INTO canvas_comments(id,thread_id,author,text,at,revision,seq,request_id) SELECT ?,?,?,?,?,NULL,COALESCE(MAX(seq),0)+1,? FROM canvas_comments WHERE thread_id=?",params![new_id("ccm"),id,author,body,now,request,id]).map_err(internal)?;
    Ok(())
}
fn mismatch() -> CoreError {
    err(
        Code::Conflict,
        "That request id was already used for a different comment",
    )
}
pub fn add(
    ctx: &Ctx,
    project: &str,
    anchor: Value,
    body: &str,
    author: &str,
    request: Option<&str>,
) -> Result<Value, CoreError> {
    let anchor = canonical_anchor(anchor)?;
    check_text(body)?;
    check_author(author)?;
    let mut db = db(ctx)?;
    store::project(&db, project)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let prior:Option<(String,String,String)>=tx.query_row("SELECT t.id,t.anchor,c.text FROM canvas_comments c JOIN canvas_threads t ON t.id=c.thread_id WHERE c.request_id=? AND c.author=? AND c.seq=1 AND t.project_id=?",params![request,author,project],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(internal)?;
    let out = if let Some((id, old, old_body)) = prior {
        if old_body != body || old != pacer_js_json::stringify(&anchor) {
            return Err(mismatch());
        }
        load(&tx, &id)?
    } else {
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM canvas_threads WHERE project_id=?",
                [project],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if count >= PROJECT_THREAD_LIMIT {
            return Err(err(
                Code::TooLarge,
                "a canvas project is limited to 2000 comment threads",
            ));
        }
        let id = new_id("cth");
        tx.execute("INSERT INTO canvas_threads(id,project_id,view,file,board,anchor,state,delivery,created_at,updated_at) VALUES(?,?,?,?,?,?,'open','draft',?,?)",params![id,project,text(&anchor,"view"),text(&anchor,"file"),text(&anchor,"board"),pacer_js_json::stringify(&anchor),ctx.now,ctx.now]).map_err(internal)?;
        insert(&tx, &id, author, body, ctx.now, request)?;
        load(&tx, &id)?
    };
    tx.commit().map_err(internal)?;
    Ok(out)
}
pub fn reply(
    ctx: &Ctx,
    id: &str,
    body: &str,
    author: &str,
    rev: Option<i64>,
    request: Option<&str>,
) -> Result<Value, CoreError> {
    check_text(body)?;
    check_author(author)?;
    let mut db = db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let cur = load(&tx, id)?;
    let prior: Option<String> = tx
        .query_row(
            "SELECT text FROM canvas_comments WHERE request_id=? AND author=? AND thread_id=?",
            params![request, author, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if let Some(old) = prior {
        if old != body {
            return Err(mismatch());
        }
        return Ok(cur);
    }
    expect(&cur, rev)?;
    let comments = cur["comments"]
        .as_array()
        .ok_or_else(|| internal("missing comments"))?;
    if comments.len() >= THREAD_COMMENT_LIMIT
        || comments
            .iter()
            .map(|c| length(text(c, "text")))
            .sum::<usize>()
            + length(body)
            > THREAD_TEXT_LIMIT
    {
        return Err(err(
            Code::TooLarge,
            "this comment thread is full; start a new one",
        ));
    }
    insert(&tx, id, author, body, ctx.now, request)?;
    tx.execute(
        "UPDATE canvas_threads SET rev=rev+1,updated_at=?,delivery=? WHERE id=?",
        params![
            ctx.now,
            if author == "human" {
                "draft"
            } else {
                text(&cur, "delivery")
            },
            id
        ],
    )
    .map_err(internal)?;
    let out = load(&tx, id)?;
    tx.commit().map_err(internal)?;
    Ok(out)
}
/// Message receipt logic is shared by state changes and delivery retries.
pub fn taken(db: &Connection, batch: &str, by: Option<&str>) -> Result<bool, CoreError> {
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='messages')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if !exists {
        return Ok(false);
    }
    let m: Option<(String, String, Option<String>)> = db
        .query_row(
            "SELECT recipient,status,turn_id FROM messages WHERE sender='human' AND request_id=?",
            [format!("canvas:{batch}")],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((to, status, turn)) = m else {
        return Ok(false);
    };
    if by.is_some_and(|by| by != to) {
        return Ok(false);
    }
    if status == "read" {
        return Ok(true);
    }
    if status != "delivered" {
        return Ok(false);
    }
    if !turn.as_deref().is_some_and(|s| s.contains("#live.")) {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM msg_turns WHERE id=? AND outcome IS NOT 'input-failed')",
        [turn],
        |r| r.get(0),
    )
    .map_err(internal)
}
pub fn mark_received(db: &Connection, id: &str, by: Option<&str>) -> Result<bool, CoreError> {
    let due=db.prepare("SELECT id,batch_id FROM canvas_comments WHERE thread_id=? AND author='human' AND sent=1 AND delivered=0").map_err(internal)?.query_map([id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
    let mut left = false;
    for (id, batch) in due {
        if let Some(batch) = batch
            && taken(db, &batch, by)?
        {
            db.execute("UPDATE canvas_comments SET delivered=1 WHERE id=?", [id])
                .map_err(internal)?;
        } else {
            left = true;
        }
    }
    Ok(left)
}
pub fn set_state(
    ctx: &Ctx,
    id: &str,
    state: &str,
    by: &str,
    revision: Option<&str>,
    rev: Option<i64>,
) -> Result<Value, CoreError> {
    if !["open", "addressed", "resolved"].contains(&state) {
        return Err(invalid(format!("unknown thread state {state}")));
    }
    check_author(by)?;
    if by != "human" && state != "addressed" {
        return Err(err(
            Code::NotAllowed,
            "Resolving or reopening a comment thread is for the person; agents can only mark it addressed.",
        ));
    }
    if state == "addressed" && revision.is_none_or(str::is_empty) {
        return Err(invalid(
            "marking a thread addressed needs the revision that addresses it",
        ));
    }
    let mut db = db(ctx)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let cur = load(&tx, id)?;
    expect(&cur, rev)?;
    if by != "human" && cur["state"] == "resolved" {
        return Err(err(
            Code::NotAllowed,
            "The person resolved this comment thread.",
        ));
    }
    let addressed = state == "addressed";
    let missed = addressed && by != "human" && mark_received(&tx, id, Some(by))?;
    let unsettled =
        by != "human" && (cur["delivery"] == "draft" || missed && cur["delivery"] == "queued");
    let way: Option<String> = if missed {
        tx.query_row("SELECT b.id FROM canvas_batches b JOIN canvas_threads t ON t.batch_id=b.id WHERE t.id=? AND b.state='queued' AND (b.claimed_at IS NOT NULL OR EXISTS(SELECT 1 FROM canvas_attachments a WHERE a.project_id=b.project_id AND a.view=b.view AND a.lease=b.handed_to AND a.participant=?))",params![id,by],|r|r.get(0)).optional().map_err(internal)?
    } else {
        None
    };
    tx.execute("UPDATE canvas_threads SET state=?,delivery=?,addressed_by=?,addressed_revision=?,addressed_batch=?,rev=rev+1,updated_at=? WHERE id=?",params![state,if addressed && !unsettled {"addressed"} else {text(&cur,"delivery")},addressed.then_some(by),if addressed {revision}else{None},way,ctx.now,id]).map_err(internal)?;
    let out = load(&tx, id)?;
    tx.commit().map_err(internal)?;
    Ok(out)
}
#[derive(Default)]
pub struct Delivery<'a> {
    pub from: Option<&'a str>,
    pub of_batch: Option<&'a str>,
    pub sent_to: Option<&'a str>,
    pub batch: Option<&'a str>,
}
/// Caller owns the transaction, allowing batches and their threads to move together.
pub fn set_delivery(
    db: &Connection,
    now: f64,
    ids: &[String],
    state: &str,
    o: Delivery<'_>,
) -> Result<Vec<String>, CoreError> {
    if !["draft", "queued", "delivered", "read", "addressed"].contains(&state) {
        return Err(invalid(format!("unknown delivery state {state}")));
    }
    let mut changed = Vec::new();
    for id in ids {
        if db.execute("UPDATE canvas_threads SET delivery=CASE WHEN ?1='delivered' AND state='addressed' AND addressed_batch=batch_id THEN 'addressed' ELSE ?1 END,sent_to=COALESCE(?2,sent_to),batch_id=COALESCE(?3,batch_id),rev=rev+1,updated_at=?4 WHERE id=?5 AND (?6 IS NULL OR delivery=?6) AND (?7 IS NULL OR batch_id=?7)",params![state,o.sent_to,o.batch,now,id,o.from,o.of_batch]).map_err(internal)?==0 {continue;}
        if state != "draft" {
            db.execute(
                "UPDATE canvas_comments SET sent=1,delivered=MAX(delivered,?) WHERE thread_id=?",
                params![i64::from(state == "delivered" || state == "read"), id],
            )
            .map_err(internal)?;
        }
        if let Some(batch) = o.batch {
            db.execute(
                "UPDATE canvas_comments SET batch_id=? WHERE thread_id=? AND delivered=0",
                params![batch, id],
            )
            .map_err(internal)?;
        }
        changed.push(id.clone());
    }
    Ok(changed)
}
