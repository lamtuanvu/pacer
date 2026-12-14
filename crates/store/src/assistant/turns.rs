//! The turn engine's writes (`startTurn`, `finishTurn`, usage, summaries and the per-conversation records in
//! `src/assistant/store.ts`), and who owns a running turn.
//!
//! A turn the Rust engine starts records its owner: the process id and that process's start identity (the
//! `pid` and `pid_start` columns). A turn is held by its owner only while a process with that id exists *and*
//! started at the recorded time, so a recycled pid never keeps a dead turn alive. TypeScript never writes either
//! column; a turn without both is judged by its age alone.
use super::{Connection, Result, has_conversation, js_bound, short_id, sql_json};
use rusqlite::{
    OptionalExtension, Transaction, TransactionBehavior, params, types::Value as SqlValue,
};
use serde_json::{Value, json};

/// The process that runs a turn: its id and its start identity (opaque text, compared for equality).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub pid: i64,
    pub start: String,
}

/// Whether a `running` turn still holds the home's one slot at `now`. Every turn older than `older_than` has
/// lost it (the engine bounds a turn well below that); a younger one holds it unless its recorded owner is gone.
pub(super) fn holds_slot(
    pid: Option<i64>,
    start: Option<&str>,
    at: f64,
    now: f64,
    older_than: f64,
    alive: &dyn Fn(i64, &str) -> bool,
) -> bool {
    if at < now - older_than {
        return false;
    }
    match (pid, start) {
        (Some(pid), Some(start)) => alive(pid, start),
        _ => true,
    }
}

/// What starting a turn came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Started {
        conversation_id: String,
        turn_id: String,
    },
    UnknownConversation,
    /// Another turn of this home is running (here or in another process): its id.
    Busy(String),
}

/// What a new turn is.
pub struct NewTurn<'a> {
    pub conversation_id: Option<&'a str>,
    pub seed_from: Option<&'a str>,
    /// The question as it is stored: already redacted.
    pub question: &'a str,
    pub scope: &'a Value,
    pub account: Option<&'a str>,
    pub backend: &'a str,
    pub now: f64,
    pub owner: Option<&'a Owner>,
    /// How old a running turn may be and still hold the slot.
    pub older_than: f64,
}

/// `startTurn`, in one immediate transaction that also checks no other turn of the home holds the slot.
pub fn start_turn(
    db: &Connection,
    turn: &NewTurn<'_>,
    alive: &dyn Fn(i64, &str) -> bool,
) -> Result<Start> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    {
        let mut stmt =
            tx.prepare("SELECT id,pid,pid_start,at FROM assistant_turns WHERE state='running'")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if let Some((id, ..)) = rows.into_iter().find(|(_, pid, start, at)| {
            holds_slot(
                *pid,
                start.as_deref(),
                *at,
                turn.now,
                turn.older_than,
                alive,
            )
        }) {
            return Ok(Start::Busy(id));
        }
    }
    let now = js_bound(turn.now);
    let conversation_id = match turn.conversation_id {
        Some(id) => {
            if !has_conversation(&tx, id)? {
                return Ok(Start::UnknownConversation);
            }
            // A chat from before this was recorded stays, from now on, where this question runs.
            tx.execute(
                "UPDATE assistant_conversations SET account=COALESCE(account,?),backend=COALESCE(backend,?) WHERE id=?",
                params![turn.account, turn.backend, id],
            )?;
            id.to_owned()
        }
        None => {
            let id = format!("conv-{}", short_id());
            tx.execute(
                "INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend) VALUES(?,?,?,?,?,?)",
                params![id, title(turn.question), now, now, turn.account, turn.backend],
            )?;
            if let Some(seed) = turn.seed_from {
                let source = tx
                    .query_row(
                        "SELECT summary FROM assistant_conversations WHERE id=?",
                        [seed],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()?;
                let Some(summary) = source else {
                    return Ok(Start::UnknownConversation);
                };
                // The copy is the new conversation's own; none of its turns are covered by it.
                if let Some(summary) = summary.filter(|s| !s.is_empty()) {
                    tx.execute(
                        "UPDATE assistant_conversations SET summary=?,summary_upto=0 WHERE id=?",
                        params![summary, id],
                    )?;
                }
            }
            id
        }
    };
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq),0)+1 FROM assistant_turns WHERE conversation_id=?",
        [&conversation_id],
        |r| r.get(0),
    )?;
    let turn_id = format!("turn-{}", short_id());
    tx.execute(
        "INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,account,scope,pid,pid_start) VALUES(?,?,?,?,?,'running',?,?,?,?)",
        params![
            turn_id,
            conversation_id,
            seq,
            now,
            turn.question,
            turn.account,
            turn.scope.to_string(),
            turn.owner.map(|o| o.pid),
            turn.owner.map(|o| o.start.as_str()),
        ],
    )?;
    start_usage(&tx, &turn_id, &conversation_id, turn.account, turn.now)?;
    tx.execute(
        "UPDATE assistant_conversations SET updated_at=? WHERE id=?",
        params![now, conversation_id],
    )?;
    tx.commit()?;
    Ok(Start::Started {
        conversation_id,
        turn_id,
    })
}

/// `question.replace(/\s+/g, " ").slice(0, 80)`: 80 UTF-16 units, never half a surrogate pair.
fn title(question: &str) -> String {
    let mut flat = String::new();
    let mut space = false;
    for c in question.chars() {
        if c.is_whitespace() {
            if !space {
                flat.push(' ');
            }
            space = true;
        } else {
            flat.push(c);
            space = false;
        }
    }
    let mut units = 0;
    flat.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 80
        })
        .collect()
}

/// A turn's tokens, as `assistant_usage` keeps them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageRow {
    pub input: u64,
    pub output: u64,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    /// `measured`, `partial` or `unknown`.
    pub coverage: String,
}

/// `startUsage`: a turn, or a summary, counts against the day from the moment it starts.
pub fn start_usage(
    db: &Connection,
    turn_id: &str,
    conversation_id: &str,
    account: Option<&str>,
    now: f64,
) -> Result<()> {
    db.execute(
        "INSERT INTO assistant_usage(turn_id,conversation_id,at,account) VALUES(?,?,?,?)",
        params![turn_id, conversation_id, js_bound(now), account],
    )?;
    Ok(())
}

/// `finishUsage`.
pub fn finish_usage(db: &Connection, turn_id: &str, usage: &UsageRow) -> Result<()> {
    let coverage = match usage.coverage.as_str() {
        "measured" | "partial" => usage.coverage.as_str(),
        _ => "unknown",
    };
    db.execute(
        "UPDATE assistant_usage SET input=?,output=?,cache_read=?,cache_write=?,coverage=? WHERE turn_id=?",
        params![
            usage.input as i64,
            usage.output as i64,
            usage.cache_read.map(|n| n as i64),
            usage.cache_write.map(|n| n as i64),
            coverage,
            turn_id
        ],
    )?;
    Ok(())
}

/// How a turn ended, with everything it keeps.
pub struct Finished<'a> {
    pub state: &'a str,
    pub answer: Option<&'a str>,
    pub error: Option<&'a str>,
    pub cards: &'a [Value],
    pub citations: &'a [Value],
    pub tool_calls: &'a [Value],
    pub usage: Option<&'a UsageRow>,
    /// The turn's journal items, each with its `id` and `seq`.
    pub items: &'a [Value],
    pub now: f64,
}

/// `finishTurn`: the final state, the answer and the journal in one write. A conversation deleted while the turn
/// ran keeps no items, and its usage is still recorded.
pub fn finish_turn(
    db: &Connection,
    turn_id: &str,
    done: &Finished<'_>,
    stringify: impl Fn(&Value) -> String,
) -> Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let updated = tx.execute(
        "UPDATE assistant_turns SET state=?,answer=?,error=?,cards=?,citations=?,tool_calls=? WHERE id=?",
        params![
            done.state,
            done.answer,
            done.error,
            stringify(&Value::Array(done.cards.to_vec())),
            stringify(&Value::Array(done.citations.to_vec())),
            stringify(&Value::Array(done.tool_calls.to_vec())),
            turn_id
        ],
    )?;
    if updated > 0 {
        for item in done.items {
            tx.execute(
                "INSERT OR REPLACE INTO assistant_items(id,turn_id,seq,body) VALUES(?,?,?,?)",
                params![
                    item["id"].as_str().unwrap_or_default(),
                    turn_id,
                    item["seq"].as_i64().unwrap_or(0),
                    stringify(item)
                ],
            )?;
        }
    }
    if let Some(usage) = done.usage {
        finish_usage(&tx, turn_id, usage)?;
    }
    tx.execute(
        "UPDATE assistant_conversations SET updated_at=? WHERE id=(SELECT conversation_id FROM assistant_turns WHERE id=?)",
        params![js_bound(done.now), turn_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// A conversation's summary and the last turn (`seq`) it stands in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub text: String,
    pub upto: i64,
}

/// `readSummary`.
pub fn read_summary(db: &Connection, conversation_id: &str) -> Result<Option<Summary>> {
    let row = db
        .query_row(
            "SELECT summary,summary_upto FROM assistant_conversations WHERE id=?",
            [conversation_id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(text, upto)| {
        text.filter(|t| !t.is_empty()).map(|text| Summary {
            text,
            upto: upto.unwrap_or(0),
        })
    }))
}

/// One answered turn after the summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answered {
    pub seq: i64,
    pub question: String,
    pub answer: String,
}

/// What a summary of a conversation would cover, and the state it is based on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsummarised {
    pub summary: Option<String>,
    pub upto: i64,
    /// Answered turns after `upto`, oldest first.
    pub turns: Vec<Answered>,
    /// The newest turn of any state: a later one means the conversation moved on.
    pub tip: i64,
    /// A turn other than the excluded one is being answered, here or in another process.
    pub busy: bool,
}

/// `unsummarised`: none when the conversation does not exist.
pub fn unsummarised(
    db: &Connection,
    conversation_id: &str,
    exclude: Option<&str>,
) -> Result<Option<Unsummarised>> {
    if !has_conversation(db, conversation_id)? {
        return Ok(None);
    }
    let summary = read_summary(db, conversation_id)?;
    let upto = summary.as_ref().map_or(0, |s| s.upto);
    let mut stmt = db.prepare("SELECT seq,question,answer FROM assistant_turns WHERE conversation_id=? AND seq>? AND state='done' AND answer IS NOT NULL ORDER BY seq")?;
    let turns = stmt
        .query_map(params![conversation_id, upto], |r| {
            Ok(Answered {
                seq: r.get(0)?,
                question: r.get(1)?,
                answer: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let tip: i64 = db.query_row(
        "SELECT COALESCE(MAX(seq),0) FROM assistant_turns WHERE conversation_id=?",
        [conversation_id],
        |r| r.get(0),
    )?;
    let busy = db
        .query_row(
            "SELECT 1 FROM assistant_turns WHERE conversation_id=? AND state='running' AND id IS NOT ?",
            params![conversation_id, exclude],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    Ok(Some(Unsummarised {
        summary: summary.map(|s| s.text),
        upto,
        turns,
        tip,
        busy,
    }))
}

/// `writeSummary`: store a summary and drop the backend session and the context figure, only while the
/// conversation is as `based` found it. False when nothing changed.
pub fn write_summary(
    db: &Connection,
    conversation_id: &str,
    based: &Unsummarised,
    text: &str,
    upto: i64,
) -> Result<bool> {
    let changed = db.execute(
        "UPDATE assistant_conversations SET summary=?,summary_upto=?,backend_session=NULL,context=NULL
         WHERE id=? AND summary IS ? AND COALESCE(summary_upto,0)=? AND COALESCE((SELECT MAX(seq) FROM assistant_turns WHERE conversation_id=?),0)=?",
        params![text, upto, conversation_id, based.summary, based.upto, conversation_id, based.tip],
    )?;
    Ok(changed > 0)
}

/// `conversationHome`: the account and backend a conversation runs on (none when it does not exist). One from
/// before this was recorded takes its newest turn's account, on an unknown backend.
pub fn conversation_home(
    db: &Connection,
    id: &str,
) -> Result<Option<(Option<String>, Option<String>)>> {
    Ok(db
        .query_row(
            "SELECT COALESCE(c.account,(SELECT t.account FROM assistant_turns t WHERE t.conversation_id=c.id ORDER BY t.seq DESC LIMIT 1)),c.backend FROM assistant_conversations c WHERE c.id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?
                        .filter(|b| b == "pacer" || b == "executor"),
                ))
            },
        )
        .optional()?)
}

/// A backend's resume handle for a conversation, with the account and backend it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendSession {
    pub handle: String,
    pub account: String,
    pub backend: String,
}

/// `readBackendSession`: a row that does not parse reads as none.
pub fn backend_session(db: &Connection, conversation_id: &str) -> Result<Option<BackendSession>> {
    let text = db
        .query_row(
            "SELECT backend_session FROM assistant_conversations WHERE id=?",
            [conversation_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let Some(value) = text.and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return Ok(None);
    };
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    Ok(match (text("handle"), text("account"), text("backend")) {
        (Some(handle), Some(account), Some(backend))
            if backend == "pacer" || backend == "executor" =>
        {
            Some(BackendSession {
                handle,
                account,
                backend,
            })
        }
        _ => None,
    })
}

/// `writeBackendSession`: store or clear a conversation's resume handle.
pub fn write_backend_session(
    db: &Connection,
    conversation_id: &str,
    session: Option<&BackendSession>,
) -> Result<()> {
    let text = session.map(|s| {
        json!({"handle": s.handle, "account": s.account, "backend": s.backend}).to_string()
    });
    db.execute(
        "UPDATE assistant_conversations SET backend_session=? WHERE id=?",
        params![text, conversation_id],
    )?;
    Ok(())
}

/// `writeConversationContext`: an estimate never replaces a figure a CLI reported.
pub fn write_conversation_context(
    db: &Connection,
    conversation_id: &str,
    used: i64,
    max: i64,
    estimated: bool,
) -> Result<()> {
    if estimated && super::conversation_context(db, conversation_id)?["estimated"] == json!(false) {
        return Ok(());
    }
    db.execute(
        "UPDATE assistant_conversations SET context=? WHERE id=?",
        params![
            json!({"used": used, "max": max, "estimated": estimated}).to_string(),
            conversation_id
        ],
    )?;
    Ok(())
}

/// `conversationWindow`: the newest answered exchanges after the summary, oldest first, at most 20 (19 with a
/// summary) and 24 KiB.
pub fn conversation_window(
    db: &Connection,
    conversation_id: &str,
    exclude: &str,
) -> Result<Vec<(String, String)>> {
    let summary = read_summary(db, conversation_id)?;
    let mut stmt = db.prepare("SELECT question,answer FROM assistant_turns WHERE conversation_id=? AND id!=? AND seq>? AND state='done' AND answer IS NOT NULL ORDER BY seq DESC LIMIT ?")?;
    let rows = stmt
        .query_map(
            params![
                conversation_id,
                exclude,
                summary.as_ref().map_or(0, |s| s.upto),
                if summary.is_some() { 19 } else { 20 }
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    let mut bytes = 0;
    for (question, answer) in rows {
        bytes += question.len() + answer.len();
        if bytes > 24 * 1024 {
            break;
        }
        out.insert(0, (question, answer));
    }
    Ok(out)
}

/// Whether a conversation has a turn other than `turn_id` (it may have used the chat's first backend session).
pub fn prior_turns(db: &Connection, conversation_id: &str, turn_id: &str) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM assistant_turns WHERE conversation_id=? AND id!=? LIMIT 1",
            params![conversation_id, turn_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The day's turns since `at` (local midnight), for the daily cap.
pub fn turns_since(db: &Connection, at: f64) -> Result<i64> {
    let row = db.query_row(
        "SELECT COUNT(*) FROM assistant_usage WHERE at>=?",
        [js_bound(at)],
        |r| r.get::<_, SqlValue>(0),
    )?;
    Ok(sql_json(row).as_i64().unwrap_or(0))
}

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;
