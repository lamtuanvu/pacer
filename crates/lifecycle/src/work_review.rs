//! The learning evidence row of a reviewed work item (`recordWorkReview`, `src/dispatch/learning.ts`).
#![allow(clippy::result_large_err)]
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// A row in `work_reviews` for the last attempt of a reviewed work item: what ran it, how long
/// it took, what it cost in the observed usage window and whether the review accepted it.
/// Nothing is written for a task without a review or an attempt; a second review of the same
/// attempt replaces the row.
pub fn record_work_review(
    db: &Connection,
    task: &Value,
    work: &Value,
    provenance: &str,
) -> Result<(), String> {
    let attempts = task["attempts"].as_array().cloned().unwrap_or_default();
    let (Some(attempt), false) = (attempts.last(), task["review"].is_null()) else {
        return Ok(());
    };
    let started = attempt["startedAt"].as_f64();
    let ended = attempt["endedAt"].as_f64();
    let duration = match (started, ended) {
        (Some(s), Some(e)) if e >= s => json!(e - s),
        _ => Value::Null,
    };
    let (a, b) = (&attempt["usageAtStart"], &attempt["usageAtEnd"]);
    let usage = if crate::work_reads::observed_usage(Some(a), Some(b)) {
        json!(b["usedPct"].as_f64().unwrap_or(0.0) - a["usedPct"].as_f64().unwrap_or(0.0))
    } else {
        Value::Null
    };
    let kind = if work["options"]["kind"].is_null() {
        task["kind"].clone()
    } else {
        work["options"]["kind"].clone()
    };
    let row = json!({
        "taskId": task["id"], "attempt": attempts.len(), "repo": task["brief"]["repo"],
        "kind": kind, "difficulty": work["options"]["difficulty"],
        "runner": attempt["executor"], "model": attempt["actualModel"],
        "settings": attempt["dispatchSettingsHash"].as_str().unwrap_or("legacy-unknown"),
        "accepted": task["review"]["accepted"], "durationS": duration, "usagePct": usage,
        "at": task["review"]["at"], "provenance": provenance,
    });
    let text = row.to_string();
    if text.len() > 256 * 1024 {
        return Err("Work record exceeds 256 KiB".into());
    }
    db.execute(
        "INSERT OR REPLACE INTO work_reviews(task_id,attempt,at,provenance,data) VALUES(?,?,?,?,?)",
        params![
            task["id"].as_str().unwrap_or_default(),
            attempts.len() as i64,
            task["review"]["at"].as_f64().unwrap_or_default(),
            provenance,
            text
        ],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn one_row_per_reviewed_attempt() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE work_reviews(task_id TEXT NOT NULL, attempt INTEGER NOT NULL, at REAL NOT NULL, provenance TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY(task_id,attempt));",
        )
        .unwrap();
        let work = json!({"options": {"difficulty": "medium", "kind": null}});
        let mut task = json!({"id": "t-1", "kind": "docs", "brief": {"repo": "/r"},
            "attempts": [{"executor": "claude-code", "startedAt": 10.0, "endedAt": 25.0}]});
        record_work_review(&db, &task, &work, "human").unwrap();
        let count = |db: &Connection| -> i64 {
            db.query_row("SELECT count(*) FROM work_reviews", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count(&db), 0, "no review, no row");
        task["review"] = json!({"accepted": true, "at": 30.0});
        record_work_review(&db, &task, &work, "human").unwrap();
        task["review"] = json!({"accepted": false, "at": 40.0});
        record_work_review(&db, &task, &work, "requesting-agent").unwrap();
        assert_eq!(count(&db), 1);
        let data: String = db
            .query_row("SELECT data FROM work_reviews", [], |r| r.get(0))
            .unwrap();
        let row: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(row["accepted"], false);
        assert_eq!(row["durationS"], 15.0);
        assert_eq!(row["kind"], "docs");
        assert_eq!(row["settings"], "legacy-unknown");
        assert_eq!(row["provenance"], "requesting-agent");
    }
}
