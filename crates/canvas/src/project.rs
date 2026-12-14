//! Project lifecycle, identity and caller/worktree scope.
use crate::{err, files, internal, invalid, store, views};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
pub fn executor(ctx: &Ctx) -> bool {
    ctx.env.get("PACER_ROLE").is_some_and(|s| s == "executor")
        || ctx
            .env
            .get("PACER_WORK_GRANT")
            .is_some_and(|s| !s.is_empty())
}
pub fn person(ctx: &Ctx) -> bool {
    !executor(ctx)
        && matches!(
            ctx.env
                .get("PACER_INTERNAL_MSG_CALLER_AUTH")
                .map(String::as_str),
            Some("app" | "session")
        )
        && !ctx.env.get("PACER_ROLE").is_some_and(|s| s == "planner")
}
pub fn scope(ctx: &Ctx) -> Result<Option<(String, PathBuf)>, CoreError> {
    if !executor(ctx) {
        return Ok(None);
    }
    // An HTTP caller's environment is the service's, so derive the task from
    // the verified bearer rather than inheriting a client-supplied task id.
    let grant_task = if ctx
        .env
        .get("PACER_WORK_GRANT")
        .is_some_and(|s| !s.is_empty())
    {
        pacer_messaging_ops::msg_ops::participant(ctx)?
            .strip_prefix("task:")
            .map(str::to_owned)
    } else {
        ctx.env.get("PACER_TASK_ID").cloned()
    };
    let tid = grant_task.as_ref().ok_or_else(|| err(Code::NotAllowed, "PACER_ROLE=executor: canvas projects are limited to your own worktree, and it is unknown."))?;
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let task = store
        .read(tid)
        .map_err(internal)?
        .ok_or_else(|| err(Code::NotAllowed, "PACER_ROLE=executor: canvas projects are limited to your own worktree, and it is unknown."))?;
    let work = task["worktree"]
        .as_str()
        .and_then(|s| Path::new(s).canonicalize().ok())
        .ok_or_else(|| err(Code::NotAllowed, "PACER_ROLE=executor: canvas projects are limited to your own worktree, and it is unknown."))?;
    Ok(Some((tid.clone(), work)))
}
pub fn allowed(ctx: &Ctx, path: &Path) -> Result<(), CoreError> {
    if let Some((_, work)) = scope(ctx)?
        && !files::ancestor(path)?.starts_with(work)
    {
        return Err(err(
            Code::NotAllowed,
            "PACER_ROLE=executor: canvas projects and exports are limited to paths inside your own worktree.",
        ));
    }
    Ok(())
}
pub fn access(ctx: &Ctx, p: &Value) -> Result<(PathBuf, String, Option<String>), CoreError> {
    if p["token"].as_str().is_none_or(str::is_empty) {
        return Err(err(Code::NotFound, "unknown canvas project"));
    }
    let root = files::ancestor(Path::new(p["root"].as_str().unwrap_or_default()))?;
    let Some((tid, work)) = scope(ctx)? else {
        return Ok((root, "base".into(), None));
    };
    if root.starts_with(&work) {
        return Ok((root, "base".into(), Some(tid)));
    }
    if let (Some(common), Some(rel)) = (p["commonDir"].as_str(), p["relPath"].as_str())
        && views::git(&work).is_some_and(|(_, _, c)| c == Path::new(common))
    {
        let copy = files::ancestor(&work.join(rel))?;
        if copy.starts_with(&work) {
            return Ok((copy, format!("task:{tid}"), Some(tid)));
        }
    }
    Err(err(
        Code::NotAllowed,
        "PACER_ROLE=executor: canvas projects and exports are limited to paths inside your own worktree.",
    ))
}
pub fn visible(task: Option<&str>, view: &str) -> bool {
    task.is_none_or(|t| view == "base" || view == format!("task:{t}"))
}
pub fn scoped(mut state: Value, task: Option<&str>) -> Value {
    for field in ["views", "boards"] {
        if let Some(rows) = state[field].as_array_mut() {
            rows.retain(|v| visible(task, v["view"].as_str().unwrap_or_default()));
        }
    }
    state
}
pub fn open(
    ctx: &Ctx,
    db: &Connection,
    folder: &Path,
    chosen: Option<&str>,
) -> Result<String, CoreError> {
    let (root, repo, rel, common) = views::place(folder);
    let id:Option<String>=db.query_row("SELECT id FROM canvas_projects WHERE (common_dir=? AND rel_path=?) OR root=? ORDER BY opened_at,id LIMIT 1",params![common.as_ref().map(|p|p.to_string_lossy()),rel,root.to_string_lossy()],|r|r.get(0)).optional().map_err(internal)?;
    let name = chosen
        .map(str::to_owned)
        .or_else(|| {
            files::index(folder)
                .ok()
                .and_then(|i| i["name"].as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| {
            folder
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
    let token = format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    );
    let id = if let Some(id) = id {
        let p = store::project(db, &id)?;
        if p["token"] == "" {
            db.execute(
                "UPDATE canvas_projects SET token=?,name=?,opened_at=? WHERE id=?",
                params![token, name, ctx.now * 1000.0, id],
            )
            .map_err(internal)?;
        }
        if p["commonDir"].is_null() {
            db.execute(
                "UPDATE canvas_projects SET common_dir=?,rel_path=? WHERE id=?",
                params![common.as_ref().map(|p| p.to_string_lossy()), rel, id],
            )
            .map_err(internal)?;
        }
        id
    } else {
        const BASE32: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
        let id = format!(
            "cnv_{}",
            (0..10)
                .map(|_| BASE32[(rand::random::<u8>() % 32) as usize] as char)
                .collect::<String>()
        );
        db.execute("INSERT INTO canvas_projects(id,root,repo,rel_path,name,token,opened_at,common_dir) VALUES(?,?,?,?,?,?,?,?)",params![id,root.to_string_lossy(),repo.as_ref().map(|p|p.to_string_lossy()),rel,name,token,ctx.now*1000.0,common.as_ref().map(|p|p.to_string_lossy())]).map_err(internal)?;
        id
    };
    if root != folder && !executor(ctx) {
        views::remember(db, &id, folder)?;
    }
    Ok(id)
}
pub fn write_index(
    db: &Connection,
    id: &str,
    rev: Option<i64>,
    root: &Path,
    base: bool,
    index: &Value,
) -> Result<(), CoreError> {
    store::bump(db, id, rev)?;
    let hash = files::write_index(root, index)?;
    if base {
        db.execute(
            "UPDATE canvas_projects SET index_hash=?,index_error=NULL WHERE id=?",
            params![hash, id],
        )
        .map_err(internal)?;
    }
    Ok(())
}
pub fn require_absolute(path: &str) -> Result<&Path, CoreError> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(invalid("path must be absolute"));
    }
    Ok(path)
}
pub fn summary(state: &Value) -> Value {
    let p = &state["project"];
    json!({"id":p["id"],"name":p["name"],"root":p["root"],"rev":p["rev"],"boards":state["boards"].as_array().map(|b|b.iter().filter(|b|b["incoming"]==false).count()).unwrap_or(0),"index_error":p["indexError"]})
}
