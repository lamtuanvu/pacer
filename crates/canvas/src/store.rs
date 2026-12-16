//! SQLite tables are shared with the TypeScript canvas during coexistence.
use crate::{err, files, internal};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::time::Duration;
pub fn db(ctx: &Ctx) -> Result<Connection, CoreError> {
    let _ = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let db = pacer_store::db_open::open_read_write(&ctx.pacer_home.join("state/tasks.db"), false)
        .map_err(internal)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(internal)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS canvas_projects(id TEXT PRIMARY KEY, root TEXT NOT NULL UNIQUE, repo TEXT, rel_path TEXT, name TEXT NOT NULL, token TEXT, rev INTEGER NOT NULL DEFAULT 0, opened_at REAL NOT NULL, index_error TEXT, index_hash TEXT, common_dir TEXT, send_mode TEXT);
CREATE TABLE IF NOT EXISTS canvas_views(project_id TEXT NOT NULL, view TEXT NOT NULL, root TEXT NOT NULL, task_id TEXT, state TEXT NOT NULL, index_error TEXT, PRIMARY KEY(project_id,view));
CREATE TABLE IF NOT EXISTS canvas_checkouts(project_id TEXT NOT NULL,root TEXT NOT NULL,name TEXT NOT NULL,PRIMARY KEY(project_id,root));
CREATE TABLE IF NOT EXISTS canvas_approvals(project_id TEXT NOT NULL,board TEXT NOT NULL,hash TEXT NOT NULL,at REAL NOT NULL,PRIMARY KEY(project_id,board));
CREATE TABLE IF NOT EXISTS canvas_view_index(project_id TEXT NOT NULL,view TEXT NOT NULL,files TEXT NOT NULL,PRIMARY KEY(project_id,view));
CREATE TABLE IF NOT EXISTS canvas_revisions(seq INTEGER PRIMARY KEY AUTOINCREMENT,project_id TEXT NOT NULL,view TEXT NOT NULL,file TEXT NOT NULL,hash TEXT NOT NULL,author TEXT NOT NULL,at REAL NOT NULL);
CREATE INDEX IF NOT EXISTS canvas_revisions_file ON canvas_revisions(project_id,file,view,seq);").map_err(internal)?;
    crate::findings::schema(&db)?;
    for (table, col, typ) in [
        ("canvas_projects", "index_hash", "TEXT"),
        ("canvas_projects", "common_dir", "TEXT"),
        ("canvas_projects", "send_mode", "TEXT"),
        ("canvas_views", "index_error", "TEXT"),
    ] {
        let mut st = db
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(internal)?;
        let names: Vec<String> = st
            .query_map([], |r| r.get(1))
            .map_err(internal)?
            .collect::<Result<_, _>>()
            .map_err(internal)?;
        if !names.iter().any(|n| n == col) {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {typ}"))
                .map_err(internal)?;
        }
    }
    Ok(db)
}
pub fn project(db: &Connection, id: &str) -> Result<Value, CoreError> {
    db.query_row("SELECT id,root,repo,rel_path,name,token,rev,opened_at,index_error,index_hash,common_dir,send_mode FROM canvas_projects WHERE id=?", [id], |r| Ok(json!({
        "id":r.get::<_,String>(0)?,"root":r.get::<_,String>(1)?,"repo":r.get::<_,Option<String>>(2)?,"relPath":r.get::<_,Option<String>>(3)?,"name":r.get::<_,String>(4)?,"token":r.get::<_,Option<String>>(5)?.unwrap_or_default(),"rev":r.get::<_,i64>(6)?,"openedAt":r.get::<_,f64>(7)?,"indexError":r.get::<_,Option<String>>(8)?,"indexHash":r.get::<_,Option<String>>(9)?,"commonDir":r.get::<_,Option<String>>(10)?,"sendMode":r.get::<_,Option<String>>(11)?.unwrap_or_else(||"batch".into())
    }))).optional().map_err(internal)?.ok_or_else(|| err(Code::NotFound, format!("unknown canvas project {id}")))
}
pub fn ids(db: &Connection) -> Result<Vec<String>, CoreError> {
    db.prepare("SELECT id FROM canvas_projects WHERE token IS NOT NULL ORDER BY opened_at,id")
        .map_err(internal)?
        .query_map([], |r| r.get(0))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}
pub fn expect(project: &Value, rev: Option<i64>) -> Result<(), CoreError> {
    if rev.is_some_and(|r| project["rev"].as_i64() != Some(r)) {
        return Err(err(
            Code::Conflict,
            format!(
                "canvas project is at revision {}, not {}",
                project["rev"],
                rev.unwrap_or_default()
            ),
        ));
    }
    Ok(())
}
pub fn bump(db: &Connection, id: &str, rev: Option<i64>) -> Result<(), CoreError> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    expect(&project(&tx, id)?, rev)?;
    tx.execute("UPDATE canvas_projects SET rev=rev+1 WHERE id=?", [id])
        .map_err(internal)?;
    tx.commit().map_err(internal)
}
pub fn cached_index(db: &Connection, id: &str, view: &str) -> Option<Value> {
    let text: String = db
        .query_row(
            "SELECT files FROM canvas_view_index WHERE project_id=? AND view=?",
            params![id, view],
            |r| r.get(0),
        )
        .ok()?;
    crate::schema::parse(text.as_bytes()).ok()
}
pub fn save_index(db: &Connection, id: &str, view: &str, index: &Value) -> Result<(), CoreError> {
    db.execute("INSERT INTO canvas_view_index(project_id,view,files) VALUES(?,?,?) ON CONFLICT(project_id,view) DO UPDATE SET files=excluded.files",params![id,view,index.to_string()]).map_err(internal)?;
    Ok(())
}
pub fn blob_path(ctx: &Ctx, hash: &str) -> Option<std::path::PathBuf> {
    (hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| {
        ctx.pacer_home
            .join("canvas/blobs")
            .join(&hash[..2])
            .join(hash)
    })
}
pub fn blob(ctx: &Ctx, hash: &str) -> Option<Vec<u8>> {
    let bytes = files::read_path(&blob_path(ctx, hash)?, files::BOARD_LIMIT).ok()?;
    (files::hash(&bytes) == hash).then_some(bytes)
}
pub fn revision(
    ctx: &Ctx,
    db: &Connection,
    id: &str,
    view: &str,
    file: &str,
    bytes: &[u8],
    author: &str,
) -> Result<bool, CoreError> {
    let hash = files::hash(bytes);
    let last: Option<String> = db.query_row("SELECT hash FROM canvas_revisions WHERE project_id=? AND view=? AND file=? ORDER BY seq DESC LIMIT 1",params![id,view,file],|r|r.get(0)).optional().map_err(internal)?;
    if last.as_deref() == Some(&hash) {
        return Ok(false);
    }
    if blob(ctx, &hash).is_none() {
        files::atomic(
            &blob_path(ctx, &hash).ok_or_else(|| internal("invalid hash"))?,
            bytes,
        )?;
    }
    db.execute(
        "INSERT INTO canvas_revisions(project_id,view,file,hash,author,at) VALUES(?,?,?,?,?,?)",
        params![id, view, file, hash, author, ctx.now * 1000.0],
    )
    .map_err(internal)?;
    Ok(true)
}
pub fn revisions(
    db: &Connection,
    id: &str,
    file: &str,
    view: Option<&str>,
) -> Result<Vec<Value>, CoreError> {
    db.prepare("SELECT view,hash,author,at FROM canvas_revisions WHERE project_id=? AND file=? AND (?3 IS NULL OR view=?3) ORDER BY seq").map_err(internal)?.query_map(params![id,file,view],|r|Ok(json!({"projectId":id,"view":r.get::<_,String>(0)?,"file":file,"hash":r.get::<_,String>(1)?,"author":r.get::<_,String>(2)?,"at":r.get::<_,f64>(3)?}))).map_err(internal)?.collect::<Result<_,_>>().map_err(internal)
}
