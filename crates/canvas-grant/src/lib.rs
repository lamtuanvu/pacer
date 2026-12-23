//! What the `canvas.projects` capability grants one tool or command call
//! (`src/plugins/canvas-grant.ts`, `src/canvas/host-grant.ts`): the registered design-canvas project
//! folders, read and write, and the sources their design systems link, read only. Nothing else. The host
//! builds the grant from its own registry; the plugin never names a path, and the trees end with the call.
//!
//! - A person's or planner's call gets the registered projects, or the one its input names.
//! - An executor's call gets only the projects inside its own task's worktree, and sources inside it.
//! - A call that names a project also gets read-only copies of the service's reports and approvals of it.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::{
    CanvasCall, CanvasGrant, CanvasScope, PluginCaller,
    tree::{MAX_TREES, TreeError, TreeGrant, TreeMode, issue},
};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

mod private;
pub use private::{HostFiles, sweep};

/// A project and its source take two trees each, so one call reaches this many projects.
pub const CALL_PROJECTS_MAX: usize = MAX_TREES / 2;
pub const BASE_VIEW: &str = "base";

/// A copy of a project in another checkout or a task's worktree.
#[derive(Clone, Debug)]
pub struct View {
    pub view: String,
    pub root: String,
    pub task_id: Option<String>,
    /// Its folder is there.
    pub ok: bool,
}

/// One open project, as the service's registry holds it.
#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub root: String,
    pub repo: Option<String>,
    pub opened_at: f64,
    pub views: Vec<View>,
}

/// The `system.source` the project folder's `canvas.json` names. It is the agent's text.
pub type SourceOf<'a> = &'a dyn Fn(&Path) -> Option<String>;

fn denied(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::CapabilityDenied, message)
}

fn refused(error: TreeError) -> CoreError {
    let code = match error.code {
        "invalid_input" => Code::InvalidInput,
        "too_large" => Code::TooLarge,
        "plugin_timeout" => Code::PluginTimeout,
        "plugin_unavailable" => Code::PluginUnavailable,
        "conflict" => Code::Conflict,
        "not_found" => Code::NotFound,
        _ => Code::CapabilityDenied,
    };
    CoreError::new(code, error.message)
}

/// `^cnv_[a-z2-7]{10}$`
pub fn is_project_id(id: &str) -> bool {
    id.strip_prefix("cnv_").is_some_and(|rest| {
        rest.len() == 10
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    })
}

/// `project-<id>` (ids have no `_` in a tree name).
pub fn project_tree(id: &str) -> String {
    format!("project-{}", id.replacen('_', "-", 1))
}
pub fn source_tree(id: &str) -> String {
    format!("source-{}", id.replacen('_', "-", 1))
}

fn real(path: impl AsRef<Path>) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// The plain names of a path below a folder: `.` dropped and `..` applied, `None` when it leaves the
/// folder, is the folder itself, or is absolute.
fn below(path: &Path) -> Option<Vec<String>> {
    let mut parts: Vec<String> = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => parts.push(name.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    (!parts.is_empty()).then_some(parts)
}

/// A source as a path below `repo`. No link is followed here; the grant checks that.
fn source_below(repo: &Path, source: &str) -> Option<Vec<String>> {
    if source.is_empty() || source.contains('\0') {
        return None;
    }
    let path = Path::new(source);
    if path.is_absolute() {
        // An absolute one counts only when it lies in the repository, `..` applied first.
        let whole = below(path.strip_prefix("/").ok()?)?;
        let base = below(repo.strip_prefix("/").ok()?)?;
        let rest = whole.strip_prefix(base.as_slice())?;
        return (!rest.is_empty()).then(|| rest.to_vec());
    }
    below(path)
}

/// The absolute folder a project's design system source lives in (real), or `None` when it links none
/// strictly inside its repository.
pub fn linked_source(root: &str, repo: Option<&str>, source: SourceOf<'_>) -> Option<PathBuf> {
    let (repo, root) = (real(repo?)?, real(root)?);
    let parts = source_below(&repo, &source(&root)?)?;
    let target = real(parts.iter().fold(repo.clone(), |p, part| p.join(part)))?;
    (target != repo && target.starts_with(&repo)).then_some(target)
}

/// Where the caller reaches a project: its folder, and the folder its linked source is relative to.
struct Place {
    root: PathBuf,
    repo: Option<PathBuf>,
}

fn place_for(project: &Project, caller: &PluginCaller) -> Option<Place> {
    let own = real(&project.root);
    let PluginCaller::Executor {
        task_id, worktree, ..
    } = caller
    else {
        return Some(Place {
            root: own?,
            repo: project.repo.as_ref().and_then(real),
        });
    };
    let worktree = real(worktree.as_ref()?)?;
    let inside = |path: &PathBuf| path.starts_with(&worktree);
    // The task's own copy of the project, else the project itself when it lives in the worktree.
    let view = project
        .views
        .iter()
        .find(|v| v.task_id.as_ref() == Some(task_id) && v.ok)
        .and_then(|v| real(&v.root))
        .filter(inside);
    Some(Place {
        root: view.or_else(|| own.filter(inside))?,
        repo: Some(worktree),
    })
}

/// A folder of the repository the call's input names to read (`from`): read only, like a linked source. A
/// file names its folder. Anything else is refused.
fn named_source(place: &Place, project: &Project, from: &Value) -> Result<String, CoreError> {
    let drive = |s: &str| {
        let b = s.as_bytes();
        b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
    };
    if from
        .as_str()
        .is_some_and(|s| s.starts_with('/') || drive(s))
    {
        return Err(denied(
            "from is a path below the repository, such as design/system, not an absolute path",
        ));
    }
    let found = from
        .as_str()
        .zip(place.repo.as_ref())
        .and_then(|(from, repo)| {
            let parts = source_below(repo, from)?;
            let target = real(parts.iter().fold(repo.clone(), |p, part| p.join(part)))?;
            target.starts_with(repo).then_some((parts, target))
        });
    let Some((mut parts, target)) = found else {
        return Err(denied(format!(
            "{}: that source is not a folder of its repository",
            project.id
        )));
    };
    if target.is_file() {
        parts.pop();
    }
    if parts.is_empty() {
        return Err(denied(
            "the repository root is not a source: name a folder of it",
        ));
    }
    Ok(parts.join("/"))
}

/// The trees of one call. `projects` are the open ones (or the one the call names, none when it is not
/// registered). A project or source the caller named must work or the call is refused; otherwise the most
/// recently opened ones it reaches are granted, and what may not be granted is left out and noted.
pub fn tree_grants(
    ctx: &Ctx,
    projects: &[Project],
    source: SourceOf<'_>,
    call: &CanvasCall<'_>,
    notes: &mut Vec<String>,
) -> Result<Vec<TreeGrant>, CoreError> {
    let named = call.project.is_some();
    if call.from.is_some() && !named {
        return Err(denied("a source to read needs the project it belongs to"));
    }
    let mut projects: Vec<&Project> = projects.iter().collect();
    if let Some(wanted) = call.project {
        projects.retain(|p| wanted.as_str() == Some(&p.id));
        if projects.is_empty() {
            return Err(denied("that project is not registered"));
        }
    }
    projects.sort_by(|a, b| b.opened_at.total_cmp(&a.opened_at));
    let grant = |name: String, root: &Path, below: &str, mode| {
        issue(&ctx.home, &ctx.pacer_home, &name, (root, below), mode).map_err(refused)
    };
    let mut trees = Vec::new();
    let mut reached = 0;
    for project in projects {
        let Some(place) = place_for(project, call.caller) else {
            if named {
                return Err(denied(match call.caller {
                    PluginCaller::Executor { .. } => {
                        "that project is not inside this task's worktree"
                    }
                    _ => "that project's folder is not available",
                }));
            }
            continue;
        };
        if reached >= CALL_PROJECTS_MAX {
            break;
        }
        let below = match (&place.repo, call.from) {
            (_, Some(from)) => Some(named_source(&place, project, from)?),
            (Some(repo), None) => {
                let base = project.repo.as_ref().map_or(repo.as_path(), Path::new);
                source(&place.root)
                    .and_then(|s| source_below(base, &s))
                    .map(|parts| parts.join("/"))
            }
            (None, None) => None,
        };
        let left_out = |what: &str, error: &CoreError| {
            format!(
                "{what} {} was left out of the call: {}",
                project.id, error.message
            )
        };
        match grant(
            project_tree(&project.id),
            &place.root,
            "",
            TreeMode::ReadWrite,
        ) {
            Ok(tree) => trees.push(tree),
            Err(error) if named => return Err(error),
            Err(error) => {
                notes.push(left_out("project", &error));
                continue;
            }
        }
        reached += 1;
        if let (Some(repo), Some(below)) = (&place.repo, below) {
            match grant(source_tree(&project.id), repo, &below, TreeMode::Read) {
                Ok(tree) => trees.push(tree),
                // Dropping a source the caller named would let the call go on as if it had none.
                Err(error) if call.from.is_some() => return Err(error),
                Err(error) => notes.push(left_out("source of project", &error)),
            }
        }
    }
    Ok(trees)
}

/// `hostGrant`: a call that names `project` also gets `reports`, `approvals` and `built`, read only, over
/// a private copy that goes when the grant is dropped, and the scope of `canvas.projects`' own methods.
pub fn host_grant(
    ctx: &Ctx,
    project: &Project,
    trees: Vec<TreeGrant>,
    files: &HostFiles,
) -> Result<CanvasGrant, CoreError> {
    let folder = files.copy(&project.id).map_err(|e| {
        CoreError::new(
            Code::Internal,
            format!("the canvas reports could not be copied: {e}"),
        )
    })?;
    let mut trees = trees;
    for name in ["reports", "approvals", "built"] {
        let root = folder.path().join(name);
        let tree = issue(
            &ctx.home,
            &ctx.pacer_home,
            name,
            (&root, ""),
            TreeMode::Read,
        );
        trees.push(tree.map_err(refused)?);
    }
    let own = project_tree(&project.id);
    let scope = trees.iter().find(|t| t.name == own).map(|tree| {
        // The view the call's project folder is: a task's copy, else the project itself.
        let view = project
            .views
            .iter()
            .find(|v| v.view != BASE_VIEW && v.ok && real(&v.root).as_ref() == Some(&tree.path));
        CanvasScope {
            project: project.id.clone(),
            view: view.map_or(BASE_VIEW, |v| &v.view).to_owned(),
            root: tree.path.clone(),
            built: folder.path().join("built"),
        }
    });
    Ok(CanvasGrant {
        trees,
        scope,
        notes: Vec::new(),
        hold: Some(Box::new(folder)),
    })
}

#[cfg(test)]
mod tests;
