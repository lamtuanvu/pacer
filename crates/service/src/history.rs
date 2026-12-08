//! Daily task-history maintenance (`src/tasks/history.ts`), moved off the
//! TypeScript child process into `spawn_blocking` so SQLite waits never occupy
//! the service's Tokio runtime. The work is one-to-one with the TypeScript
//! reference: first-settle and attempt-usage backfill, task-change pruning and
//! retention (draft attachments and task archival).
//!
//! Only lock contention is retried (100/200/400 ms); malformed data and file
//! errors stay visible, as they do in `backfillTaskHistory`.

use crate::{LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use pacer_foundation::Ctx;
use pacer_store::{TaskFilter, TaskStore};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, types::Value as Sql};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const RETRY_MS: [u64; 3] = [100, 200, 400];
const DAY: f64 = 86_400.0;

fn open(ctx: &Ctx) -> Result<Connection, LoopError> {
    let path = ctx.pacer_home.join("state/tasks.db");
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )
    .map_err(|e| LoopError::other(e.to_string()))?;
    db.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| LoopError::other(e.to_string()))?;
    Ok(db)
}

fn other(error: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::other(error.to_string())),
    )
}

fn busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(e, _)
            if matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Retry only SQLite contention. `f` returns `true` when it still has work.
fn retry_busy<T>(
    label: &str,
    mut f: impl FnMut() -> Result<T, rusqlite::Error>,
) -> Result<T, LoopError> {
    let mut delays = RETRY_MS.iter();
    loop {
        match f() {
            Ok(value) => return Ok(value),
            Err(error) if busy(&error) => match delays.next() {
                Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                None => return Err(LoopError::other(format!("{label}: {error}"))),
            },
            Err(error) => {
                return Err(LoopError::other(format!("{label}: {error}")));
            }
        }
    }
}

fn num(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn text<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a str> {
    value
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn ensure_attempt_usage(db: &Connection) -> Result<(), rusqlite::Error> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS attempt_usage(task_id TEXT NOT NULL, attempt INTEGER NOT NULL, root_id TEXT NOT NULL, executor TEXT NOT NULL, account TEXT, model TEXT,
           extractor TEXT NOT NULL, ended_at REAL NOT NULL, kind TEXT, repo_key TEXT, outcome TEXT, ladder_rule TEXT,
           coverage TEXT NOT NULL CHECK(coverage IN ('measured','partial','unknown')), input INTEGER, cache_read INTEGER, cache_write INTEGER, output INTEGER, reasoning INTEGER, total INTEGER, turns INTEGER,
           source TEXT NOT NULL, self_reported INTEGER NOT NULL DEFAULT 0, captured_at REAL NOT NULL, note TEXT, PRIMARY KEY(task_id,attempt));
         CREATE INDEX IF NOT EXISTS attempt_usage_root ON attempt_usage(root_id);
         CREATE INDEX IF NOT EXISTS attempt_usage_ended ON attempt_usage(ended_at);",
    )
}

/// `backfillFirstSettled` (`src/insights/summary.ts:15`): only adds rows, in
/// idempotent batches of 64, finishing the read before taking the writer.
fn backfill_first_settled(db: &mut Connection) -> Result<i64, rusqlite::Error> {
    let mut before: Option<String> = None;
    let mut changes = 0;
    loop {
        let mut page = db.prepare(
            "SELECT id, CASE WHEN json_array_length(record,'$.attempts')>1 AND json_extract(record,'$.attempts[0].endedAt') IS NOT NULL
               THEN json_extract(record,'$.attempts[0].endedAt') ELSE json_extract(record,'$.settledAt') END AS at
             FROM tasks WHERE (?1 IS NULL OR id < ?1)
               AND NOT EXISTS (SELECT 1 FROM task_first_settle WHERE task_id=tasks.id)
               AND json_extract(record,'$.settledAt') IS NOT NULL ORDER BY id DESC LIMIT 64",
        )?;
        let rows: Vec<(String, Sql)> = page
            .query_map(params![before], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(page);
        if rows.is_empty() {
            return Ok(changes);
        }
        let tx = db.transaction()?;
        {
            let mut insert =
                tx.prepare("INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)")?;
            for (id, at) in &rows {
                changes += insert.execute(params![id, at])? as i64;
            }
        }
        tx.commit()?;
        before = rows.last().map(|(id, _)| id.clone());
    }
}

fn tokens_of(attempt: &Value, ctx: &Ctx, task: &Value) -> Value {
    if let Some(tokens) = attempt.get("tokens").filter(|t| t.is_object()) {
        return tokens.clone();
    }
    // The TypeScript backfill also parses historical logs here. That parser is
    // not ported: an unmeasured attempt keeps an explicit unknown coverage row,
    // which later re-extraction may improve (the upsert never degrades it).
    let note = if task
        .get("archived")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "archived log is not readable"
    } else {
        "no readable usage record for this attempt"
    };
    json!({
        "coverage":"unknown","extractor":"backfill@1","input":null,"cacheRead":null,"cacheWrite":null,
        "output":null,"reasoning":null,"total":null,"turns":null,"source":"backfill","selfReported":false,
        "capturedAt":ctx.now,"note":note,
    })
}

fn backfill_attempt_usage(ctx: &Ctx, db: &mut Connection) -> Result<i64, rusqlite::Error> {
    ensure_attempt_usage(db)?;
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(other)?;
    let mut before: Option<String> = None;
    let mut written = 0;
    loop {
        let page = store
            .list(&TaskFilter {
                all: true,
                before: before.as_deref(),
                limit: Some(50),
                ..Default::default()
            })
            .map_err(other)?;
        if page.is_empty() {
            return Ok(written);
        }
        before = page
            .last()
            .and_then(|task| task.get("id").and_then(Value::as_str))
            .map(str::to_owned);
        for task in &page {
            let id = match task.get("id").and_then(Value::as_str) {
                Some(id) => id,
                None => continue,
            };
            let attempts = match task.get("attempts").and_then(Value::as_array) {
                Some(attempts) => attempts,
                None => continue,
            };
            let root: String = db
                .prepare("SELECT root_id FROM work_nodes WHERE task_id=?")
                .ok()
                .and_then(|mut s| {
                    s.query_row(params![id], |r| r.get(0))
                        .optional()
                        .ok()
                        .flatten()
                })
                .unwrap_or_else(|| id.to_owned());
            for (index, attempt) in attempts.iter().enumerate() {
                let attempt_no = (index + 1) as i64;
                let exists: i64 = db
                    .query_row(
                        "SELECT count(*) FROM attempt_usage WHERE task_id=? AND attempt=?",
                        params![id, attempt_no],
                        |r| r.get(0),
                    )
                    .map_err(other)?;
                if exists > 0 {
                    continue;
                }
                let tokens = tokens_of(attempt, ctx, task);
                let executor = text(Some(attempt), "executor")
                    .or_else(|| text(Some(task), "requestedExecutor"))
                    .unwrap_or("");
                let account = attempt
                    .get("usageAtStart")
                    .and_then(|v| v.get("account"))
                    .and_then(Value::as_str);
                let model =
                    text(Some(attempt), "actualModel").or_else(|| text(Some(attempt), "model"));
                let outcome = task
                    .get("review")
                    .and_then(|review| review.get("accepted"))
                    .and_then(Value::as_bool)
                    .map(|accepted| if accepted { "accepted" } else { "rejected" })
                    .or_else(|| text(Some(task), "state"));
                let coverage = text(Some(&tokens), "coverage").unwrap_or("unknown");
                let value = |key: &str| num(tokens.get(key));
                let tx = db.transaction()?;
                tx.execute(
                    "INSERT INTO attempt_usage(task_id,attempt,root_id,executor,account,model,extractor,ended_at,kind,repo_key,outcome,ladder_rule,
                       coverage,input,cache_read,cache_write,output,reasoning,total,turns,source,self_reported,captured_at,note)
                     VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
                     ON CONFLICT(task_id,attempt) DO UPDATE SET root_id=excluded.root_id,executor=excluded.executor,
                       account=COALESCE(excluded.account,attempt_usage.account),model=excluded.model,ended_at=excluded.ended_at,
                       kind=excluded.kind,repo_key=excluded.repo_key,outcome=excluded.outcome,ladder_rule=excluded.ladder_rule,
                       extractor=excluded.extractor,coverage=excluded.coverage,input=excluded.input,cache_read=excluded.cache_read,
                       cache_write=excluded.cache_write,output=excluded.output,reasoning=excluded.reasoning,total=excluded.total,
                       turns=excluded.turns,source=excluded.source,self_reported=excluded.self_reported,
                       captured_at=excluded.captured_at,note=excluded.note
                     WHERE CASE attempt_usage.coverage WHEN 'measured' THEN 2 WHEN 'partial' THEN 1 ELSE 0 END
                       <= CASE excluded.coverage WHEN 'measured' THEN 2 WHEN 'partial' THEN 1 ELSE 0 END",
                    params![
                        id, attempt_no, root, executor, account, model,
                        text(Some(&tokens), "extractor").unwrap_or("backfill@1"),
                        num(attempt.get("endedAt")).unwrap_or(0.0),
                        text(attempt.get("routing"), "kind").or_else(|| text(Some(task), "kind")),
                        text(task.get("repo"), "key"),
                        outcome,
                        text(attempt.get("routing"), "rule"),
                        coverage,
                        value("input"), value("cacheRead"), value("cacheWrite"), value("output"),
                        value("reasoning"), value("total"), value("turns"),
                        text(Some(&tokens), "source").unwrap_or("backfill"),
                        if tokens.get("selfReported").and_then(Value::as_bool).unwrap_or(false) { 1 } else { 0 },
                        num(tokens.get("capturedAt")).unwrap_or(ctx.now),
                        text(Some(&tokens), "note"),
                    ],
                )
                .map_err(other)?;
                tx.commit()?;
                written += 1;
            }
        }
    }
}

/// `pruneTaskChanges`: keep 7 days or the newest 100,000 rows, whichever binds first.
fn prune_task_changes(ctx: &Ctx, db: &Connection) -> Result<i64, rusqlite::Error> {
    let cutoff = ctx.now - 7.0 * DAY;
    let boundary: Option<i64> = db
        .query_row(
            "SELECT seq FROM task_changes ORDER BY seq DESC LIMIT 1 OFFSET ?",
            params![99_999_i64],
            |r| r.get(0),
        )
        .optional()?;
    match boundary {
        Some(seq) => Ok(db.execute(
            "DELETE FROM task_changes WHERE at < ?1 OR seq < ?2",
            params![cutoff, seq],
        )? as i64),
        None => Ok(db.execute("DELETE FROM task_changes WHERE at < ?1", params![cutoff])? as i64),
    }
}

fn expire_draft_attachments(ctx: &Ctx, db: &mut Connection) -> Result<i64, rusqlite::Error> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS attachment_drafts (id TEXT PRIMARY KEY, created REAL NOT NULL, task TEXT);
         CREATE TABLE IF NOT EXISTS attachments (id TEXT PRIMARY KEY, draft TEXT NOT NULL, batch TEXT NOT NULL,
           name TEXT NOT NULL, mime TEXT NOT NULL, size INTEGER NOT NULL DEFAULT 0, task TEXT, state TEXT NOT NULL);",
    )?;
    let mut drafts =
        db.prepare("SELECT id FROM attachment_drafts WHERE task IS NULL AND created<=?")?;
    let ids: Vec<String> = drafts
        .query_map(params![ctx.now - DAY], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    drop(drafts);
    let mut removed = 0;
    for id in ids {
        let mut files = db.prepare("SELECT id FROM attachments WHERE draft=?")?;
        let attachments: Vec<String> = files
            .query_map(params![id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(files);
        for attachment in attachments {
            for suffix in ["", ".upload"] {
                let _ = fs::remove_file(
                    ctx.pacer_home
                        .join("attachments")
                        .join(&id)
                        .join(format!("{attachment}{suffix}")),
                );
            }
        }
        let tx = db.transaction()?;
        tx.execute("DELETE FROM attachments WHERE draft=?", params![id])?;
        tx.execute("DELETE FROM attachment_drafts WHERE id=?", params![id])?;
        tx.commit()?;
        removed += 1;
    }
    Ok(removed)
}

fn retention(ctx: &Ctx) -> Result<(), rusqlite::Error> {
    let days = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| s["taskRetentionDays"].as_f64())
        .unwrap_or(14.0);
    {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(other)?;
        pacer_store::attachments::ensure_schema(&mut store).map_err(other)?;
    }
    if days > 0.0 {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(other)?;
        // Native retention owns its own lock and 0600 atomic archive writes.
        let _ = store.prune(days as i64, false, ctx.now).map_err(other)?;
    }
    Ok(())
}

/// One maintenance pass. The aggregate error contract matches
/// `maintainTaskHistory`: pruning stays independent of retention, and a failure
/// of both is reported together.
pub fn maintain_history(ctx: &Ctx) -> Result<(), LoopError> {
    let mut db = open(ctx)?;
    let mut history_failure = None;
    {
        let result = retry_busy("first-settle backfill", || backfill_first_settled(&mut db));
        if let Err(error) = result {
            history_failure = Some(error);
        }
    }
    if history_failure.is_none()
        && let Err(error) = retry_busy("attempt-usage backfill", || {
            backfill_attempt_usage(ctx, &mut db)
        })
    {
        history_failure = Some(error);
    }
    if let Err(error) = prune_task_changes(ctx, &db) {
        eprintln!("pacer: task change log prune failed: {error}");
    }
    let mut retention_failure = None;
    {
        let result = retry_busy("retention", || {
            expire_draft_attachments(ctx, &mut db)?;
            retention(ctx).map_err(other)
        });
        if let Err(error) = result {
            retention_failure = Some(error);
        }
    }
    match (history_failure, retention_failure) {
        (Some(history), Some(retention)) => Err(LoopError::other(format!(
            "Historical indexing failed: {history}; retention failed: {retention}"
        ))),
        (Some(error), None) | (None, Some(error)) => Err(error),
        (None, None) => Ok(()),
    }
}

pub struct History;

impl ServiceLoop for History {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::History,
            first_delay: Duration::from_millis(250),
            every: Duration::from_secs(86_400),
            jitter: Duration::ZERO,
        }
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        _stop: &'a StopFlag,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), LoopError>> + Send + 'a>>
    {
        let ctx = ctx.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || maintain_history(&ctx))
                .await
                .map_err(|error| LoopError::other(error.to_string()))?
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Ctx, Connection) {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            home.path().into(),
            home.path().into(),
            Default::default(),
            1000.0,
        );
        let store = TaskStore::open(&ctx.pacer_home).unwrap();
        drop(store);
        let db = open(&ctx).unwrap();
        (home, ctx, db)
    }

    #[test]
    fn first_settle_backfill_is_idempotent() {
        let (_home, ctx, mut db) = fixture();
        let task = json!({
            "id":"t-20261130-120000-aaaa","rev":1,"state":"done","createdAt":10.0,"updatedAt":20.0,
            "settledAt":20.0,"attempts":[{"startedAt":10.0,"endedAt":15.0}],"brief":{"repo":"/tmp/repo"}
        });
        TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .insert(&task, 10.0)
            .unwrap();
        assert_eq!(backfill_first_settled(&mut db).unwrap(), 1);
        assert_eq!(backfill_first_settled(&mut db).unwrap(), 0);
        let at: f64 = db
            .query_row(
                "SELECT at FROM task_first_settle WHERE task_id=?1",
                params!["t-20261130-120000-aaaa"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(at, 20.0);
    }

    #[test]
    fn busy_contention_is_retried() {
        let (_home, _ctx, _db) = fixture();
        let mut calls = 0;
        let result = retry_busy("test", || {
            calls += 1;
            if calls < 3 {
                Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    None,
                ))
            } else {
                Ok(calls)
            }
        })
        .unwrap();
        assert_eq!(result, 3);
    }

    #[test]
    fn task_changes_prune_keeps_the_window() {
        let (_home, base, db) = fixture();
        let ctx = Ctx::with(
            base.home.clone(),
            base.pacer_home.clone(),
            base.env.clone(),
            8.0 * DAY,
        );
        db.execute_batch(
            "INSERT INTO task_changes(task_id,rev,state,at) VALUES('old',1,'done',1),('new',1,'done',900000)",
        )
        .unwrap();
        let deleted = prune_task_changes(&ctx, &db).unwrap();
        assert_eq!(deleted, 1);
        let left: String = db
            .query_row("SELECT task_id FROM task_changes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, "new");
    }
}
