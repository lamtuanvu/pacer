//! `_task-history`: read historical records/logs, write only idempotent derived indexes,
//! then run retention independently (`src/tasks/history.ts`).
use pacer_foundation::Ctx;
use pacer_lifecycle::AdmissionState;
use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::Value;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn s(v: &Value) -> Option<&str> {
    v.as_str()
}
fn backfill(ctx: &Ctx) -> Result<()> {
    let mut state = AdmissionState::open(&ctx.pacer_home)?;
    let db = state.tasks.connection()?;
    let mut before: Option<String> = None;
    loop {
        let rows: Vec<(String, f64)> = {
            let mut stmt = db.prepare("SELECT id, CASE WHEN json_array_length(record,'$.attempts')>1 AND json_extract(record,'$.attempts[0].endedAt') IS NOT NULL THEN json_extract(record,'$.attempts[0].endedAt') ELSE json_extract(record,'$.settledAt') END FROM tasks WHERE (?1 IS NULL OR id<?1) AND NOT EXISTS(SELECT 1 FROM task_first_settle WHERE task_id=tasks.id) AND json_extract(record,'$.settledAt') IS NOT NULL ORDER BY id DESC LIMIT 64")?;
            stmt.query_map([&before], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        if rows.is_empty() {
            break;
        }
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        for (id, at) in &rows {
            tx.execute(
                "INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)",
                params![id, at],
            )?;
        }
        tx.commit()?;
        before = rows.last().map(|r| r.0.clone());
    }
    before = None;
    let mut written = 0;
    loop {
        let tasks: Vec<Value> = {
            let mut stmt = db.prepare(
                "SELECT record FROM tasks WHERE (?1 IS NULL OR id<?1) ORDER BY id DESC LIMIT 50",
            )?;
            let rows = stmt
                .query_map([&before], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.iter()
                .map(|r| serde_json::from_str(r))
                .collect::<std::result::Result<_, _>>()?
        };
        if tasks.is_empty() {
            break;
        }
        before = tasks.last().and_then(|t| s(&t["id"])).map(str::to_owned);
        for task in tasks {
            let id = s(&task["id"]).ok_or("task without id")?;
            for (ordinal, a) in task["attempts"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let index = ordinal + 1;
                let exists: i64 = db.query_row(
                    "SELECT count(*) FROM attempt_usage WHERE task_id=? AND attempt=?",
                    params![id, index as i64],
                    |r| r.get(0),
                )?;
                if exists > 0 {
                    continue;
                }
                let tokens = a
                    .get("tokens")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| super::tokens::extract(ctx, &task, a, index));
                let root: String = db
                    .query_row(
                        "SELECT root_id FROM work_nodes WHERE task_id=?",
                        [id],
                        |r| r.get(0),
                    )
                    .unwrap_or_else(|_| id.into());
                let outcome = if let Some(review) = task.get("review").filter(|v| v.is_object()) {
                    Some(if review["accepted"] == true {
                        "accepted"
                    } else {
                        "rejected"
                    })
                } else {
                    s(&task["state"])
                };
                let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
                tx.execute("INSERT OR IGNORE INTO attempt_usage(task_id,attempt,root_id,executor,account,model,extractor,ended_at,kind,repo_key,outcome,ladder_rule,coverage,input,cache_read,cache_write,output,reasoning,total,turns,source,self_reported,captured_at,note) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![id,index as i64,root,s(&a["executor"]).unwrap_or(""),s(&a["usageAtStart"]["account"]),s(&a["actualModel"]).or(s(&a["model"])),s(&tokens["extractor"]).unwrap_or("backfill@1"),a["endedAt"].as_f64().unwrap_or(ctx.now),s(&a["routing"]["kind"]).or(s(&task["kind"])),s(&task["repo"]["key"]),outcome,s(&a["routing"]["rule"]),s(&tokens["coverage"]).unwrap_or("unknown"),tokens["input"].as_f64(),tokens["cacheRead"].as_f64(),tokens["cacheWrite"].as_f64(),tokens["output"].as_f64(),tokens["reasoning"].as_f64(),tokens["total"].as_f64(),tokens["turns"].as_f64(),s(&tokens["source"]).unwrap_or("executor-text"),i32::from(tokens["selfReported"]==true),tokens["capturedAt"].as_f64().unwrap_or(ctx.now),s(&tokens["note"])])?;
                tx.commit()?;
                written += 1;
                #[cfg(feature = "test-seams")]
                if ctx
                    .env
                    .get("PACER_TEST_HISTORY_CRASH_AFTER")
                    .and_then(|v| v.parse::<usize>().ok())
                    == Some(written)
                {
                    std::process::exit(86);
                }
            }
        }
    }
    let _ = written;
    Ok(())
}
fn busy(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(rusqlite::Error::SqliteFailure(e, _)) = error.downcast_ref::<rusqlite::Error>() {
        return e.code == rusqlite::ErrorCode::DatabaseBusy;
    }
    error.source().is_some_and(busy)
}
pub(super) fn maintain(ctx: &Ctx) -> Result<()> {
    let mut history = Ok(());
    for attempt in 0..4 {
        history = backfill(ctx);
        if history.as_ref().err().is_some_and(|e| busy(e.as_ref())) && attempt < 3 {
            std::thread::sleep(std::time::Duration::from_millis(100 << attempt));
        } else {
            break;
        }
    }
    // Cleanup always runs, even if historical indexing failed.
    let retention = pacer_cleanup::maintain(ctx).map_err(std::io::Error::other);
    match (history, retention) {
        (Err(h), Err(r)) => {
            Err(format!("Historical indexing failed: {h}; retention failed: {r}").into())
        }
        (Err(h), _) => Err(h),
        (_, Err(r)) => Err(r.into()),
        _ => Ok(()),
    }
}
