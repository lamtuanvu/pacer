//! Git identity uses only local .git/commondir/HEAD files; no child processes.
use crate::{files, internal, store};
use pacer_foundation::{Ctx, api::CoreError};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
pub fn git(path: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let real = path.canonicalize().ok()?;
    for top in real.ancestors() {
        let dot = top.join(".git");
        let gd = if dot.is_dir() {
            dot
        } else if dot.is_file() {
            let text = fs::read_to_string(dot).ok()?;
            top.join(text.trim().strip_prefix("gitdir:")?.trim())
        } else {
            continue;
        };
        let common = fs::read_to_string(gd.join("commondir"))
            .map(|s| gd.join(s.trim()))
            .unwrap_or_else(|_| gd.clone())
            .canonicalize()
            .ok()?;
        return Some((top.into(), gd, common));
    }
    None
}
pub fn place(folder: &Path) -> (PathBuf, Option<PathBuf>, Option<String>, Option<PathBuf>) {
    let Some((top, _, common)) = git(folder) else {
        return (folder.into(), None, None, None);
    };
    let rel = folder
        .strip_prefix(&top)
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .into_owned();
    if common.file_name().is_some_and(|n| n == ".git")
        && let Some(main) = common.parent()
    {
        let copy = main.join(&rel);
        if copy.join("canvas.json").is_file() {
            return (
                copy.canonicalize().unwrap_or(copy),
                Some(main.into()),
                Some(rel),
                Some(common),
            );
        }
    }
    (folder.into(), Some(top), Some(rel), Some(common))
}
pub fn branch(root: &Path) -> Option<String> {
    let (_, gd, _) = git(root)?;
    fs::read_to_string(gd.join("HEAD"))
        .ok()?
        .trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
}
pub fn remember(db: &Connection, id: &str, root: &Path) -> Result<(), CoreError> {
    let (top, gd, _) = git(root).ok_or_else(|| internal("checkout has no git identity"))?;
    let basename = if top.join(".git").is_file() {
        gd.file_name()
    } else {
        top.file_name()
    };
    let name: String = basename
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let name = if name.trim_matches('-').is_empty() {
        "checkout"
    } else {
        name.trim_matches('-')
    };
    let mut unique = name.to_owned();
    let mut n = 2;
    while db
        .query_row(
            "SELECT 1 FROM canvas_checkouts WHERE project_id=? AND name=? AND root<>?",
            params![id, unique, root.to_string_lossy()],
            |_| Ok(()),
        )
        .is_ok()
    {
        unique = format!("{}-{n}", &name[..name.len().min(28)]);
        n += 1;
    }
    db.execute(
        "INSERT OR IGNORE INTO canvas_checkouts(project_id,root,name) VALUES(?,?,?)",
        params![id, root.to_string_lossy(), unique],
    )
    .map_err(internal)?;
    Ok(())
}
pub fn counts(task: &Value) -> bool {
    if task["archived"].as_bool() == Some(true)
        || task["dismissed"].as_bool() == Some(true)
        || task["worktree"].as_str().is_none()
    {
        return false;
    }
    matches!(task["state"].as_str(), Some("running" | "needs_input"))
        || (matches!(task["state"].as_str(), Some("done" | "partial"))
            && task["review"].is_null()
            && task["resolved"].is_null()
            && task["retriedBy"].is_null())
}
pub fn discover(ctx: &Ctx, db: &Connection, p: &Value) -> Result<Vec<Value>, CoreError> {
    let id = p["id"].as_str().unwrap_or_default();
    let root = Path::new(p["root"].as_str().unwrap_or_default());
    let row = |view: &str, path: &Path, task: Option<&str>| json!({"projectId":id,"view":view,"root":path,"taskId":task,"state":if path.is_dir(){"ok"}else{"missing"}});
    let mut views = vec![row("base", root, None)];
    if let (Some(common), Some(rel)) = (p["commonDir"].as_str(), p["relPath"].as_str()) {
        let tasks = pacer_store::TaskStore::open(&ctx.pacer_home)
            .map_err(internal)?
            .list(&pacer_store::TaskFilter {
                all: true,
                ..Default::default()
            })
            .map_err(internal)?;
        for task in tasks.iter().filter(|t| counts(t)) {
            let work = Path::new(task["worktree"].as_str().unwrap_or_default());
            let copy = work.join(rel);
            if copy.canonicalize().ok().as_deref() == Some(root) || copy == root {
                continue;
            }
            let same = git(work)
                .or_else(|| {
                    task["brief"]["repo"]
                        .as_str()
                        .and_then(|s| git(Path::new(s)))
                })
                .is_some_and(|(_, _, c)| c == Path::new(common));
            if !same {
                continue;
            }
            let tid = task["id"].as_str().unwrap_or_default();
            let view = format!("task:{tid}");
            if !copy.is_dir() {
                if work.is_dir() {
                    continue;
                }
                let known=db.query_row("SELECT 1 FROM canvas_views WHERE project_id=? AND view=? UNION SELECT 1 FROM canvas_revisions WHERE project_id=? AND view=? LIMIT 1",params![id,view,id,view], |_|Ok(())).is_ok();
                if !known {
                    continue;
                }
            }
            let mut v = row(&view, &copy, Some(tid));
            v["_author"] = task["result"]["executor"]
                .as_str()
                .or(task["executor"].as_str())
                .or_else(|| {
                    task["attempts"]
                        .as_array()
                        .and_then(|a| a.last())
                        .and_then(|a| a["executor"].as_str())
                })
                .or(task["requestedExecutor"].as_str())
                .unwrap_or("task")
                .into();
            views.push(v);
        }
        let checkouts: Vec<(String, String)> = db
            .prepare("SELECT root,name FROM canvas_checkouts WHERE project_id=? ORDER BY name")
            .map_err(internal)?
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(internal)?
            .collect::<Result<_, _>>()
            .map_err(internal)?;
        for (path, name) in checkouts {
            let path = Path::new(&path);
            if !path.is_dir() {
                db.execute(
                    "DELETE FROM canvas_checkouts WHERE project_id=? AND root=?",
                    params![id, path.to_string_lossy()],
                )
                .map_err(internal)?;
                continue;
            }
            if views.iter().any(|v| {
                Path::new(v["root"].as_str().unwrap_or_default())
                    .canonicalize()
                    .ok()
                    == path.canonicalize().ok()
            }) {
                continue;
            }
            views.push(row(&format!("checkout:{name}"), path, None));
        }
    }
    views[1..].sort_by(|a, b| {
        pacer_js_json::js_semantics::locale_compare(
            a["view"].as_str().unwrap_or_default(),
            b["view"].as_str().unwrap_or_default(),
        )
    });
    Ok(views)
}
pub fn settle(db: &Connection, p: &Value) -> Result<Value, CoreError> {
    if let (Some(common), Some(rel)) = (p["commonDir"].as_str(), p["relPath"].as_str()) {
        let common = Path::new(common);
        if common.file_name().is_some_and(|n| n == ".git")
            && let Some(main) = common.parent()
        {
            let copy = main.join(rel);
            if copy.join("canvas.json").is_file() {
                let copy = files::ancestor(&copy)?;
                if p["root"].as_str() != copy.to_str()
                    && db
                        .execute(
                            "UPDATE canvas_projects SET root=?,repo=? WHERE id=?",
                            params![
                                copy.to_string_lossy(),
                                main.to_string_lossy(),
                                p["id"].as_str()
                            ],
                        )
                        .is_ok()
                {
                    let _ = remember(
                        db,
                        p["id"].as_str().unwrap_or_default(),
                        Path::new(p["root"].as_str().unwrap_or_default()),
                    );
                    return store::project(db, p["id"].as_str().unwrap_or_default());
                }
            }
        }
    }
    Ok(p.clone())
}
