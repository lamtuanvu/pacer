//! A scan is the sole source of canvas project/board events. Diff memory moves only
//! after the outbox append succeeds, and scanning occurs under the outbox lock.
use crate::{err, files, internal, locked, store, views};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
static PUBLISHED: LazyLock<Mutex<HashMap<(PathBuf, String), Value>>> =
    LazyLock::new(Mutex::default);
fn read_index(
    db: &Connection,
    id: &str,
    view: &str,
    root: &Path,
    fallback: &Value,
) -> (Value, Option<String>, Option<String>) {
    match crate::signatures::read(root, "canvas.json") {
        Ok((summary, _)) => {
            match summary
                .index
                .unwrap_or_else(|| Err("canvas.json is too large".into()))
            {
                Ok(i) => (i, None, summary.hash),
                Err(e) => (
                    store::cached_index(db, id, view).unwrap_or_else(|| fallback.clone()),
                    Some(e),
                    summary.hash,
                ),
            }
        }
        Err(e) => (
            store::cached_index(db, id, view).unwrap_or_else(|| fallback.clone()),
            Some(if e.code == Code::NotFound {
                "canvas.json is missing".into()
            } else {
                e.message
            }),
            None,
        ),
    }
}

pub fn scan(ctx: &Ctx, db: &Connection, id: &str) -> Result<Value, CoreError> {
    scan_with_writes_hook(ctx, db, id, || {})
}

// The callback is private to this crate: tests pause at the view-write boundary
// while a preview reader uses its own SQLite connection.
pub(crate) fn scan_with_writes_hook(
    ctx: &Ctx,
    db: &Connection,
    id: &str,
    between_writes: impl FnOnce(),
) -> Result<Value, CoreError> {
    let p = store::project(db, id)?;
    let mut p = views::settle(db, &p)?;
    let mut views = views::discover(ctx, db, &p)?;
    let empty = json!({"v":1,"name":p["name"],"boards":[]});
    let root = PathBuf::from(p["root"].as_str().unwrap_or_default());
    let (base, error, hash) = read_index(db, id, "base", &root, &empty);
    if root.is_dir() && (p["indexHash"] != json!(hash) || p["indexError"] != json!(error)) {
        db.execute(
            "UPDATE canvas_projects SET rev=rev+1,index_hash=?,index_error=? WHERE id=?",
            params![hash, error, id],
        )
        .map_err(internal)?;
        p = store::project(db, id)?;
    }
    if error.is_none() {
        store::save_index(db, id, "base", &base)?;
    }
    let mut boards: Vec<Value> = Vec::new();
    for view in &mut views {
        let name = view["view"].as_str().unwrap_or("base").to_owned();
        let author = view["_author"]
            .as_str()
            .unwrap_or(if view["taskId"].is_null() {
                "checkout"
            } else {
                "task"
            })
            .to_owned();
        view.as_object_mut().map(|v| v.remove("_author"));
        let vroot = PathBuf::from(view["root"].as_str().unwrap_or_default());
        let (index, problem) = if name == "base" {
            (base.clone(), error.clone())
        } else {
            let (i, e, _) = read_index(db, id, &name, &vroot, &base);
            if e.is_none() {
                store::save_index(db, id, &name, &i)?;
            }
            (i, e)
        };
        view["indexError"] = json!(problem);
        if name != "base" && view["state"] != "ok" {
            continue;
        }
        for entry in index["boards"].as_array().into_iter().flatten() {
            let mut b = entry.clone();
            let file = entry["file"].as_str().unwrap_or_default();
            let read = crate::signatures::read(&vroot, file);
            let hash = read.as_ref().ok().and_then(|(s, _)| s.hash.clone());
            let problem = match &read {
                Ok((s, _)) => s.problem,
                Err(_) => Some("missing_file"),
            };
            if name != "base" {
                if problem == Some("missing_file") {
                    continue;
                }
                let same = boards.iter().find(|b| {
                    b["view"] == "base" && b["id"] == entry["id"] && b["file"] == entry["file"]
                });
                if same.is_some_and(|b| {
                    if hash.is_some() {
                        b["hash"] == json!(hash)
                    } else {
                        b["problem"] == "too_large"
                    }
                }) {
                    continue;
                }
            }
            if let Some(hash) = &hash {
                let latest: Option<String> = db.query_row("SELECT hash FROM canvas_revisions WHERE project_id=? AND view=? AND file=? ORDER BY seq DESC LIMIT 1", params![id, name, file], |r| r.get(0)).ok();
                if latest.as_ref() != Some(hash) {
                    // A hit carries no bytes. Reload only to record a new revision and
                    // verify it still matches the hash observed by this scan.
                    let bytes = match &read {
                        Ok((_, Some(bytes))) => Some(bytes.clone()),
                        _ => files::read(&vroot, file, files::BOARD_LIMIT).ok(),
                    };
                    if let Some(bytes) = bytes.filter(|b| files::hash(b) == *hash) {
                        store::revision(
                            ctx,
                            db,
                            id,
                            &name,
                            file,
                            &bytes,
                            if name == "base" || view["taskId"].is_null() {
                                "file"
                            } else {
                                &author
                            },
                        )?;
                    }
                }
            }
            b["view"] = json!(name);
            b["hash"] = json!(hash);
            b["incoming"] = json!(name != "base");
            if let Some(problem) = problem {
                b["problem"] = problem.into();
            }
            if name != "base" {
                b["author"] = json!(author);
            }
            if entry["status"] == "approved" {
                let approved: Option<String> = db
                    .query_row(
                        "SELECT hash FROM canvas_approvals WHERE project_id=? AND board=?",
                        params![id, entry["id"].as_str()],
                        |r| r.get(0),
                    )
                    .ok();
                if name != "base" || hash.is_none() || hash != approved {
                    b["status"] = "ready".into();
                    b["status_note"] = json!(if name.starts_with("task:") {
                        "approved in the task's file, not by a person"
                    } else if name == "base" && approved.is_some() {
                        "approval lapsed: the board changed after the person approved it"
                    } else {
                        "approved in file, not by a person"
                    });
                }
            }
            crate::findings::shown(ctx, db, id, &name, &vroot, &mut b)?;
            boards.push(b);
        }
    }
    sync_views(db, id, &views, between_writes)?;
    let branch = views::branch(&root);
    Ok(
        json!({"project":p,"views":views,"boards":boards,"sections":base.get("sections").cloned().unwrap_or(json!([])),"branch":branch}),
    )
}
// Retain unchanged rows like TS syncViews, and publish the entire view diff
// atomically to preview readers that do not take the canvas writer lock.
fn sync_views(
    db: &Connection,
    id: &str,
    views: &[Value],
    between_writes: impl FnOnce(),
) -> Result<(), CoreError> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    let stored = tx
        .prepare("SELECT view,root,task_id,state,index_error FROM canvas_views WHERE project_id=?")
        .map_err(internal)?
        .query_map([id], |row| {
            Ok(json!({
                "view": row.get::<_, String>(0)?,
                "root": row.get::<_, String>(1)?,
                "taskId": row.get::<_, Option<String>>(2)?,
                "state": row.get::<_, String>(3)?,
                "indexError": row.get::<_, Option<String>>(4)?,
            }))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    for gone in stored
        .iter()
        .filter(|old| !views.iter().any(|v| v["view"] == old["view"]))
    {
        tx.execute(
            "DELETE FROM canvas_views WHERE project_id=? AND view=?",
            params![id, gone["view"].as_str()],
        )
        .map_err(internal)?;
    }
    between_writes();
    for v in views {
        if stored.iter().any(|old| {
            ["view", "root", "taskId", "state", "indexError"]
                .iter()
                .all(|key| old[key] == v[key])
        }) {
            continue;
        }
        tx.execute(
            "INSERT INTO canvas_views(project_id,view,root,task_id,state,index_error)
             VALUES(?,?,?,?,?,?)
             ON CONFLICT(project_id,view) DO UPDATE SET
               root=excluded.root,task_id=excluded.task_id,state=excluded.state,index_error=excluded.index_error
             WHERE canvas_views.root IS NOT excluded.root
                OR canvas_views.task_id IS NOT excluded.task_id
                OR canvas_views.state IS NOT excluded.state
                OR canvas_views.index_error IS NOT excluded.index_error",
            params![id,v["view"].as_str(),v["root"].as_str(),v["taskId"].as_str(),v["state"].as_str(),v["indexError"].as_str()],
        ).map_err(internal)?;
    }
    tx.commit().map_err(internal)
}
fn project_value(s: &Value) -> Value {
    let p = &s["project"];
    let mut v = crate::project::summary(s);
    for (key, value) in [
        ("views", s["views"].clone()),
        ("sections", s["sections"].clone()),
        ("branch", s["branch"].clone()),
        ("send_mode", p["sendMode"].clone()),
    ] {
        v[key] = value;
    }
    v
}
fn board_map(s: &Value) -> HashMap<String, Value> {
    s["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| {
            (
                format!(
                    "{}/{}",
                    b["view"].as_str().unwrap_or_default(),
                    b["id"].as_str().unwrap_or_default()
                ),
                b.clone(),
            )
        })
        .collect()
}
pub fn events(old: Option<&Value>, new: &Value) -> Vec<Value> {
    let id = new["project"]["id"].as_str().unwrap_or_default();
    let mut out = Vec::new();
    if old.map(project_value).as_ref() != Some(&project_value(new)) {
        out.push(json!({"type":"entity","data":{"kind":"canvas_project","id":id,"value":project_value(new)}}));
    }
    let old = old.map(board_map).unwrap_or_default();
    let new = board_map(new);
    let mut keys: Vec<_> = old.keys().chain(new.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        if old.get(&key) == new.get(&key) {
            continue;
        }
        let data = if let Some(b) = new.get(&key) {
            let mut b = b.clone();
            b["projectId"] = json!(id);
            json!({"kind":"canvas_board","id":format!("{id}/{key}"),"value":b})
        } else {
            json!({"kind":"canvas_board","id":format!("{id}/{key}"),"removed":true})
        };
        out.push(json!({"type":"entity","data":data}));
    }
    out
}
pub fn state(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
    let mut result = None;
    let pending = std::cell::RefCell::new(None);
    let key = (ctx.pacer_home.clone(), id.to_owned());
    let commit = |_: &[Value]| {
        if let Some(state) = pending.borrow_mut().take() {
            PUBLISHED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone(), state);
        }
        Ok(())
    };
    let report = pacer_store::publish::publish_from(
        ctx,
        || {
            let scanned = locked(ctx, || {
                let db = store::db(ctx)?;
                let p = store::project(&db, id)?;
                if p["token"] == "" {
                    return Err(err(Code::NotFound, "unknown canvas project"));
                }
                scan(ctx, &db, id)
            });
            match scanned {
                Ok(state) => {
                    let memory = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
                    let out = events(memory.get(&key), &state);
                    *pending.borrow_mut() = Some(state.clone());
                    result = Some(Ok(state));
                    Ok(out)
                }
                Err(e) => {
                    let message = e.message.clone();
                    result = Some(Err(e));
                    Err(std::io::Error::other(message))
                }
            }
        },
        None,
        Some(&commit),
    );
    result.unwrap_or_else(|| Err(internal(report.errors.join("; "))))
}
/// Lock order: check/close, then link (publication), then canvas (scan/store).
/// Hold through publication so close's removal cannot precede a stale finding.
pub(crate) fn with_close_lock<T>(
    ctx: &Ctx,
    f: impl FnOnce() -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    pacer_foundation::lock::with_lock(ctx, "canvas-check-close", Default::default(), f)
        .map_err(internal)?
}
pub fn close(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    with_close_lock(ctx, || close_locked(ctx, id))
}
fn close_locked(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    // A close is also a scan result: an empty closed state removes all entities.
    let key = (ctx.pacer_home.clone(), id.to_owned());
    let report = pacer_store::publish::publish_from(
        ctx,
        || {
            locked(ctx,||{
            let db=store::db(ctx)?;let old=scan(ctx,&db,id)?;
            db.execute("UPDATE canvas_projects SET token=NULL WHERE id=?",[id]).map_err(internal)?;
            db.execute("DELETE FROM canvas_views WHERE project_id=?",[id]).map_err(internal)?;
            let mut out=events(Some(&old),&json!({"project":old["project"],"boards":[],"views":[],"sections":[]}));
            // Drop checks and person overrides with their removal events, without scanning the closed project.
            out.extend(crate::check::forget_findings(ctx,id,None,None)?);
            out.retain(|e|e["data"]["kind"]!="canvas_project");
            out.push(json!({"type":"entity","data":{"kind":"canvas_project","id":id,"removed":true}}));PUBLISHED.lock().unwrap_or_else(|e|e.into_inner()).remove(&key);Ok(out)
        }).map_err(|e|std::io::Error::other(e.message))
        },
        None,
        None,
    );
    if !report.errors.is_empty() {
        return Err(internal(report.errors.join("; ")));
    }
    crate::report::forget(ctx, id, None);
    Ok(())
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
