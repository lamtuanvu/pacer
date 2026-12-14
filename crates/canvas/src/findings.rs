//! Content-scoped findings and check ledger; table shapes match the Bun owner.
use crate::{files, internal};
use pacer_foundation::{Ctx, api::CoreError};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock};

pub fn schema(db: &Connection) -> Result<(), CoreError> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS canvas_findings(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL,project_id TEXT NOT NULL,view TEXT NOT NULL,board TEXT NOT NULL,hash TEXT NOT NULL,plugin TEXT NOT NULL,rule TEXT NOT NULL,severity TEXT NOT NULL,message TEXT NOT NULL,selector TEXT,viewport TEXT,theme TEXT);
CREATE INDEX IF NOT EXISTS canvas_findings_board ON canvas_findings(project_id,view,board);
CREATE TABLE IF NOT EXISTS canvas_finding_overrides(project_id TEXT NOT NULL,view TEXT NOT NULL,board TEXT NOT NULL,key TEXT NOT NULL,at REAL NOT NULL,PRIMARY KEY(project_id,view,board,key));
CREATE TABLE IF NOT EXISTS canvas_check_kinds(project_id TEXT NOT NULL,kind TEXT NOT NULL,PRIMARY KEY(project_id,kind));
CREATE TABLE IF NOT EXISTS canvas_check_projects(project_id TEXT PRIMARY KEY,applies INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS canvas_checks(project_id TEXT NOT NULL,view TEXT NOT NULL,board TEXT NOT NULL,key TEXT NOT NULL,signature TEXT NOT NULL,hash TEXT NOT NULL,at REAL NOT NULL,PRIMARY KEY(project_id,view,board));").map_err(internal)
}

pub fn plain(text: &str, max: usize, fallback: &str) -> String {
    static ESC: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?|\x{009b}[0-?]*[ -/]*[@-~]|\x1b.").unwrap_or_else(|e| panic!("constant regex: {e}"))
    });
    static CONTROL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"[\x00-\x1f\x7f-\x{009f}\x{200b}-\x{200f}\x{2028}-\x{202e}\x{2060}-\x{2069}\x{feff}]+",
        )
        .unwrap_or_else(|e| panic!("constant regex: {e}"))
    });
    let no_esc = ESC.replace_all(text, "");
    let line = CONTROL.replace_all(&no_esc, " ");
    let line: String = line.trim().chars().take(max).collect();
    if line.is_empty() {
        fallback.to_owned()
    } else {
        line
    }
}

pub fn with_ids(id: &str, view: &str, board: &str, hash: &str, drafts: Vec<Value>) -> Vec<Value> {
    let mut seen = HashMap::<String, usize>::new();
    drafts
        .into_iter()
        .map(|mut f| {
            let base = pacer_js_json::stringify(&json!([
                id,
                view,
                board,
                f["plugin"],
                f["rule"],
                f["severity"],
                f["message"],
                f["selector"].as_str().unwrap_or(""),
                f["viewport"].as_str().unwrap_or(""),
                f["theme"].as_str().unwrap_or("")
            ]));
            let n = seen.entry(base.clone()).or_default();
            f["id"] = json!(format!(
                "fnd_{}",
                &files::hash(format!("{base}\0{n}").as_bytes())[..12]
            ));
            *n += 1;
            f["projectId"] = json!(id);
            f["view"] = json!(view);
            f["board"] = json!(board);
            f["hash"] = json!(hash);
            f
        })
        .collect()
}
pub fn stored(db: &Connection, id: &str) -> Result<Vec<Value>, CoreError> {
    db.prepare("SELECT id,view,board,hash,plugin,rule,severity,message,selector,viewport,theme FROM canvas_findings WHERE project_id=? ORDER BY seq").map_err(internal)?.query_map([id], |r| {
        let mut f=json!({"id":r.get::<_,String>(0)?,"projectId":id,"view":r.get::<_,String>(1)?,"board":r.get::<_,String>(2)?,"hash":r.get::<_,String>(3)?,"plugin":r.get::<_,String>(4)?,"rule":r.get::<_,String>(5)?,"severity":r.get::<_,String>(6)?,"message":r.get::<_,String>(7)?});
        for (col,key) in [(8,"selector"),(9,"viewport"),(10,"theme")] { if let Some(v)=r.get::<_,Option<String>>(col)? { f[key]=json!(v); } } Ok(f)
    }).map_err(internal)?.collect::<Result<_,_>>().map_err(internal)
}
pub fn replace(
    ctx: &Ctx,
    id: &str,
    view: &str,
    board: &str,
    content: (&str, &str, &str),
    found: &[Value],
) -> Result<bool, CoreError> {
    let (key, signature, hash) = content;
    let db = crate::store::db(ctx)?;
    let tx = rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let old: Vec<_> = stored(&tx, id)?
        .into_iter()
        .filter(|f| f["view"] == view && f["board"] == board)
        .collect();
    let changed = old != found;
    if changed {
        tx.execute(
            "DELETE FROM canvas_findings WHERE project_id=? AND view=? AND board=?",
            params![id, view, board],
        )
        .map_err(internal)?;
        for f in found {
            tx.execute("INSERT INTO canvas_findings(id,project_id,view,board,hash,plugin,rule,severity,message,selector,viewport,theme) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",params![f["id"].as_str(),id,view,board,hash,f["plugin"].as_str(),f["rule"].as_str(),f["severity"].as_str(),f["message"].as_str(),f["selector"].as_str(),f["viewport"].as_str(),f["theme"].as_str()]).map_err(internal)?;
        }
    }
    tx.execute("INSERT INTO canvas_checks(project_id,view,board,key,signature,hash,at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(project_id,view,board) DO UPDATE SET key=excluded.key,signature=excluded.signature,hash=excluded.hash,at=excluded.at",params![id,view,board,key,signature,hash,ctx.now*1000.0]).map_err(internal)?;
    tx.commit().map_err(internal)?;
    Ok(changed)
}
pub fn record(
    db: &Connection,
    id: &str,
    view: &str,
    board: &str,
) -> Result<Option<(String, String)>, CoreError> {
    db.query_row(
        "SELECT key,signature FROM canvas_checks WHERE project_id=? AND view=? AND board=?",
        params![id, view, board],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(internal)
}
pub fn overridden(db: &Connection, id: &str, view: &str, board: &str, key: &str) -> bool {
    db.query_row("SELECT 1 FROM canvas_finding_overrides WHERE project_id=? AND view=? AND board=? AND key=?",params![id,view,board,key], |_|Ok(())).optional().ok().flatten().is_some()
}
pub fn override_content(
    ctx: &Ctx,
    id: &str,
    view: &str,
    board: &str,
    key: &str,
) -> Result<(), CoreError> {
    crate::store::db(ctx)?.execute("INSERT INTO canvas_finding_overrides(project_id,view,board,key,at) VALUES(?,?,?,?,?) ON CONFLICT(project_id,view,board,key) DO UPDATE SET at=excluded.at",params![id,view,board,key,ctx.now*1000.0]).map_err(internal)?;
    Ok(())
}
pub fn forget(
    db: &Connection,
    id: &str,
    board: Option<&str>,
    view: Option<&str>,
) -> Result<(), CoreError> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    for table in [
        "canvas_findings",
        "canvas_checks",
        "canvas_finding_overrides",
    ] {
        tx.execute(&format!("DELETE FROM {table} WHERE project_id=? AND (?2 IS NULL OR board=?2) AND (?3 IS NULL OR view=?3)"),params![id,board,view]).map_err(internal)?;
    }
    tx.commit().map_err(internal)
}

/// Scan-time gate: file-written ready/approved never bypasses blocking findings.
pub fn shown(
    ctx: &Ctx,
    db: &Connection,
    id: &str,
    view: &str,
    root: &std::path::Path,
    b: &mut Value,
) -> Result<(), CoreError> {
    if !matches!(b["status"].as_str(), Some("ready" | "approved")) {
        return Ok(());
    }
    let Some(hash) = b["hash"].as_str() else {
        return Ok(());
    };
    let board = b["id"].as_str().unwrap_or_default();
    let rec = record(db, id, view, board)?;
    let applies: bool = db
        .query_row(
            "SELECT applies FROM canvas_check_projects WHERE project_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let key = if rec.is_some() {
        crate::report::content_key(
            ctx,
            id,
            view,
            root,
            b["file"].as_str().unwrap_or_default(),
            hash,
        )
        .ok()
    } else {
        None
    };
    let n:i64=db.query_row("SELECT COUNT(*) FROM canvas_findings WHERE project_id=? AND view=? AND board=? AND hash=? AND severity='block'",params![id,view,board,hash],|r|r.get(0)).map_err(internal)?;
    let overridden = key.as_deref().is_some_and(|key| {
        rec.as_ref().is_some_and(|r| r.0 == key) && overridden(db, id, view, board, key)
    });
    if n > 0 && !overridden {
        b["status"] = json!("draft");
        b["status_note"] = json!(format!(
            "{n} blocking finding{} open: fix {} or have the person override",
            if n == 1 { "" } else { "s" },
            if n == 1 { "it" } else { "them" }
        ));
    } else if rec.as_ref().map_or(applies, |r| Some(&r.0) != key.as_ref()) {
        b["status"] = json!("draft");
        b["status_note"] =
            json!("checking: ready waits until the check plugins have looked at this content");
    }
    Ok(())
}
