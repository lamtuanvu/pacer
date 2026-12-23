//! What the plugin host of this service gets from the crates beside it: the built-in `pacer-design`, the
//! canvas projects a call may reach (`pacer_canvas_grant` over the canvas store), and the skill files that
//! follow a plugin.
#![allow(clippy::result_large_err)]
use super::plugin_skills;
use pacer_canvas_grant::{
    BASE_VIEW, HostFiles, Project, View, host_grant, is_project_id, tree_grants,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::{
    CanvasCall, CanvasGrant, CanvasGrants, Host, SkillFollow, set_skill_follow,
};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, sync::Arc};

/// Most boards one call gets reports for.
const BOARDS_MAX: usize = 12;
/// A stored report: the upload and the few fields that say what it is of.
const REPORT_MAX_BYTES: u64 = 2 * 1024 * 1024 + 4096;

/// Wires the serving host.
pub fn bind(host: &Host) {
    let design: Arc<dyn pacer_plugin_ops::bundled::Builtin> = Arc::new(pacer_design::Design);
    host.set_builtins([(pacer_design::ID, design)].into());
    host.set_canvas_grants(Arc::new(Grants));
    set_skill_follow(Arc::new(Skills));
}

struct Grants;

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// The open projects, or the one named: none when that is not an open project's id.
fn projects(db: &Connection, named: Option<&Value>) -> Result<Vec<Project>, CoreError> {
    let wanted = named.map(|id| id.as_str().filter(|id| is_project_id(id)).unwrap_or(""));
    let mut views = db
        .prepare(
            "SELECT view,root,task_id,state FROM canvas_views WHERE project_id=? ORDER BY rowid",
        )
        .map_err(internal)?;
    let mut rows = db
        .prepare("SELECT id,root,repo,opened_at FROM canvas_projects WHERE token IS NOT NULL AND (?1 IS NULL OR id=?1)")
        .map_err(internal)?;
    let found = rows
        .query_map([wanted], |r| {
            Ok(Project {
                id: r.get(0)?,
                root: r.get(1)?,
                repo: r.get(2)?,
                opened_at: r.get(3)?,
                views: Vec::new(),
            })
        })
        .map_err(internal)?;
    let mut projects: Vec<Project> = found.collect::<Result<_, _>>().map_err(internal)?;
    for project in &mut projects {
        let found = views
            .query_map([&project.id], |r| {
                Ok(View {
                    view: r.get(0)?,
                    root: r.get(1)?,
                    task_id: r.get(2)?,
                    ok: r.get::<_, String>(3)? == "ok",
                })
            })
            .map_err(internal)?;
        project.views = found.collect::<Result<_, _>>().map_err(internal)?;
    }
    Ok(projects)
}

/// The design system source a project folder's `canvas.json` names.
fn source(root: &Path) -> Option<String> {
    let index = pacer_canvas::files::index(root).ok()?;
    index["system"]["source"].as_str().map(str::to_owned)
}

/// The service's approvals of a project, and the current reports of the boards the call names, or of the
/// approved ones: the base view's, at the board's current content, so a render of an executor's copy or of
/// older system files is never among them.
fn host_files(
    ctx: &Ctx,
    db: &Connection,
    project: &str,
    boards: Option<&[String]>,
) -> Result<HostFiles, CoreError> {
    let mut files = HostFiles::default();
    let mut rows = db
        .prepare("SELECT board,hash FROM canvas_approvals WHERE project_id=?")
        .map_err(internal)?;
    let found = rows
        .query_map(params![project], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(internal)?;
    files.approvals = found
        .collect::<Result<BTreeMap<String, String>, _>>()
        .map_err(internal)?;
    let state = pacer_canvas::scan::state(ctx, project)?;
    let list = |key: &str| state[key].as_array().into_iter().flatten();
    let root = list("views").find(|v| v["view"] == BASE_VIEW);
    let root = root.and_then(|v| v["root"].as_str()).unwrap_or_default();
    let named = boards.filter(|boards| !boards.is_empty());
    let wanted = list("boards")
        .filter(|b| b["view"] == BASE_VIEW)
        .filter_map(|b| Some((b["id"].as_str()?, b["file"].as_str()?, b["hash"].as_str()?)))
        .filter(|(id, _, hash)| match named {
            Some(boards) => boards.iter().any(|board| board == id),
            None => files
                .approvals
                .get(*id)
                .is_some_and(|approved| approved == hash),
        });
    for (id, file, hash) in wanted.take(BOARDS_MAX) {
        let key =
            pacer_canvas::report::content_key(ctx, project, BASE_VIEW, Path::new(root), file, hash);
        let Ok(key) = key else { continue };
        let folder = ctx.pacer_home.join("canvas/reports").join(project).join(id);
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        let mut reports: Vec<_> = entries
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_str().unwrap_or_default();
                name.starts_with(&format!("{key}-")) && name.ends_with(".json")
            })
            .map(|entry| entry.path())
            .filter(|path| {
                fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= REPORT_MAX_BYTES)
            })
            .collect();
        reports.sort();
        files.reports.extend(reports);
    }
    Ok(files)
}

impl CanvasGrants for Grants {
    fn grant(&self, ctx: &Ctx, call: &CanvasCall<'_>) -> Result<CanvasGrant, CoreError> {
        let db = pacer_canvas::store::db(ctx)?;
        let projects = projects(&db, call.project)?;
        let mut notes = Vec::new();
        let trees = tree_grants(ctx, &projects, &source, call, &mut notes)?;
        let mut grant = match (call.project, projects.first()) {
            (Some(_), Some(project)) => {
                let files = host_files(ctx, &db, &project.id, call.boards.as_deref())?;
                host_grant(ctx, project, trees, &files)?
            }
            _ => CanvasGrant {
                trees,
                ..CanvasGrant::default()
            },
        };
        grant.notes = notes;
        Ok(grant)
    }
}

struct Skills;

impl SkillFollow for Skills {
    fn follow(&self, ctx: &Ctx, id: &str, taking: bool) -> Vec<String> {
        plugin_skills::follow(ctx, id, taking)
    }
}
