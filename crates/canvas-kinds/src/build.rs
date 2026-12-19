//! Starting a build from approved boards (`canvas.kind.build`, `src/canvas/build.ts`): the person's
//! step after approval. It never decides what an approval is and never names a kind.
//!   1. the workflow is checked first (an unknown one is refused with the installed list);
//!   2. each board must be shown as approved by the service's own records, never by canvas.json;
//!   3. the kind's own `handoffTool` is called as the person's own tool call;
//!   4. the run's brief names the handoff files (repository-relative) and the check command.
use crate::{Runs, StartRequest, conflict, err, internal, invalid, kinds, not_found, utf16};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::Tools;
use pacer_workflow_branch::seed;
use regex::Regex;
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

/// The workflow a build starts when none is named: a workflow of the pacer-dev plugin.
const DEFAULT_BUILD_WORKFLOW: &str = "pacer-dev/feature";
const BUILD_BOARDS_MAX: usize = 12;
const HANDOFF_FILE_MAX: usize = 1024 * 1024;
const HANDOFF_DIR: &str = "handoff/";
const SHOWN_PATHS_MAX: usize = 10;

static PROJECT_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^cnv_[a-z2-7]{10}$").expect("id"));
static BOARD_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").expect("board"));
static TOOL_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,63}$").expect("tool"));
static PLUGIN_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,63}$").expect("plugin"));
static SAFE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_. @+-]*(/[A-Za-z0-9_.@+-][A-Za-z0-9_. @+-]*)*$")
        .expect("path")
});
static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").expect("hash"));
static UNSAFE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[`"'<>\\{}$\x00-\x1f\x7f]+"#).expect("plain"));

/// Agent-written words, on one line and without the characters that would open code.
fn plain(text: &str, max: usize) -> String {
    let one = UNSAFE.replace_all(text, " ");
    let collapsed = one.split_whitespace().collect::<Vec<_>>().join(" ");
    String::from_utf16_lossy(&collapsed.encode_utf16().take(max).collect::<Vec<u16>>())
}

fn bad(why: &str) -> CoreError {
    conflict(format!(
        "the handoff tool answered with something that is not a handoff of the boards asked for ({why})"
    ))
}

struct Plan {
    workflow: String,
    repo: String,
    title: String,
    brief: String,
    handoff: Vec<String>,
    files: Vec<(String, String)>,
    base: (String, String),
    boards: Vec<String>,
}

/// The installed workflow ids a build may start (not invalid, not disabled).
fn startable(ctx: &Ctx) -> Result<Vec<String>, CoreError> {
    let mut ids: Vec<String> =
        pacer_workflow::defs::with_store(ctx, |db| pacer_workflow::defs::list_definitions(db))?
            .iter()
            .filter(|d| d["invalid"] != true && d["disabled"] != true)
            .filter_map(|d| d["id"].as_str().map(str::to_owned))
            .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

fn build_workflow(ctx: &Ctx, requested: Option<&str>) -> Result<String, CoreError> {
    let workflow = requested.unwrap_or(DEFAULT_BUILD_WORKFLOW);
    let installed = startable(ctx)?;
    let id = workflow.split('@').next().unwrap_or_default();
    if installed.iter().any(|i| i == id) {
        return Ok(workflow.to_owned());
    }
    let list = if installed.is_empty() {
        "none".to_owned()
    } else {
        installed.join(", ")
    };
    let what = match requested {
        None => format!("the default build workflow {DEFAULT_BUILD_WORKFLOW} is not installed"),
        Some(w) => format!("unknown workflow '{w}'"),
    };
    let hint = if requested.is_none() {
        "Name one with --workflow <id>.".to_owned()
    } else {
        format!("Pick one of: {list}")
    };
    Err(not_found(format!("{what}. Installed workflows: {list}"))
        .hint(hint)
        .data(Map::from_iter([("installed".to_owned(), json!(installed))])))
}

/// A file name the plugin gave, as a path in the project's handoff folder.
fn plain_path(path: &Value) -> Result<String, CoreError> {
    let Some(path) = path.as_str().filter(|p| SAFE_PATH.is_match(p)) else {
        return Err(bad("a file name is not plain"));
    };
    if path
        .split('/')
        .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(bad("a file is outside the project folder"));
    }
    if !path.starts_with(HANDOFF_DIR) {
        return Err(bad(&format!(
            "a file is outside the project's {HANDOFF_DIR} folder"
        )));
    }
    Ok(path.to_owned())
}

type Handoff = (Vec<(String, String)>, Vec<(String, String, bool)>);

/// What a plugin says is data: exactly the boards asked for, and files that stay in the folder.
fn parse_handoff(text: &str, asked: &[String]) -> Result<Handoff, CoreError> {
    let raw: Value = serde_json::from_str(text).map_err(|_| bad("not JSON"))?;
    let (Some(files), Some(boards)) = (raw["files"].as_array(), raw["boards"].as_array()) else {
        return Err(bad("wrong shape"));
    };
    if files.is_empty() || files.len() > 4 * BUILD_BOARDS_MAX {
        return Err(bad("wrong shape"));
    }
    let mut out = vec![];
    for f in files {
        let Some(text) = f["text"].as_str().filter(|t| utf16(t) <= HANDOFF_FILE_MAX) else {
            return Err(bad("a file has no text, or too much"));
        };
        out.push((plain_path(&f["path"])?, text.to_owned()));
    }
    if out.iter().map(|f| &f.0).collect::<HashSet<_>>().len() != out.len() {
        return Err(bad("a file is named twice"));
    }
    let mut entries = vec![];
    for b in boards {
        let (Some(board), Some(hash)) = (
            b["board"].as_str(),
            b["hash"].as_str().filter(|h| HASH.is_match(h)),
        ) else {
            return Err(bad("a board entry is not valid"));
        };
        entries.push((board.to_owned(), hash.to_owned(), b["verify"] == true));
    }
    let names: HashSet<&String> = entries.iter().map(|b| &b.0).collect();
    if names.len() != entries.len()
        || entries.len() != asked.len()
        || asked.iter().any(|id| !names.contains(id))
    {
        return Err(bad("other boards than asked for"));
    }
    Ok((out, entries))
}

fn shown_paths(paths: &[String]) -> String {
    let mut text = paths
        .iter()
        .take(SHOWN_PATHS_MAX)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > SHOWN_PATHS_MAX {
        text.push_str(&format!(" and {} more", paths.len() - SHOWN_PATHS_MAX));
    }
    text
}

/// Paths in the project folder from a NUL-separated git listing, without the handoff folder.
fn design_paths(listing: &str, prefix: &str, field: impl Fn(&str) -> String) -> Vec<String> {
    let handoff = if prefix.is_empty() {
        HANDOFF_DIR.to_owned()
    } else {
        format!("{prefix}/{HANDOFF_DIR}")
    };
    listing
        .split('\0')
        .filter(|e| !e.is_empty())
        .map(field)
        .filter(|p| !p.starts_with(&handoff))
        .collect()
}

/// The run builds from its base plus the handoff, so the design there must be the one the person
/// approved here: nothing uncommitted in the project folder, and nothing that differs between the
/// run's base and the person's HEAD.
fn design_at_base(ctx: &Ctx, repo: &str, prefix: &str) -> Result<(String, String), CoreError> {
    let at = if prefix.is_empty() { "." } else { prefix };
    let status = seed::git(
        ctx,
        repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
            at,
        ],
        30,
    )?;
    if status.code != 0 {
        return Err(err(
            Code::Unavailable,
            "git could not say whether the design is committed",
        )
        .hint(plain(&status.stderr, 300)));
    }
    let uncommitted = design_paths(&status.stdout, prefix, |e| e.chars().skip(3).collect());
    if !uncommitted.is_empty() {
        return Err(conflict(format!("commit the design first: {}", shown_paths(&uncommitted)))
            .hint("A build run starts from the committed boards; commit or put back these changes, then build again.")
            .data(Map::from_iter([("uncommitted".to_owned(), json!(uncommitted.iter().take(100).collect::<Vec<_>>()))])));
    }
    let base = seed::resolve_base(ctx, repo)?;
    let diff = seed::git(
        ctx,
        repo,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            &base.base_sha,
            "HEAD",
            "--",
            at,
        ],
        30,
    )?;
    if diff.code != 0 {
        return Err(err(
            Code::Unavailable,
            "git could not compare the design with the run's base",
        )
        .hint(plain(&diff.stderr, 300)));
    }
    let differ = design_paths(&diff.stdout, prefix, str::to_owned);
    if !differ.is_empty() {
        let name = plain(&base.base_ref, 120);
        return Err(conflict(format!(
            "the run's base {name} does not have the design you approved: {}",
            shown_paths(&differ)
        ))
        .hint(format!("A build run starts from {name}. Merge or push the design to it (or set execution.base_branch to the branch that has it), then build again."))
        .data(Map::from_iter([("differ".to_owned(), json!(differ.iter().take(100).collect::<Vec<_>>()))])));
    }
    Ok((base.base_ref, base.base_sha))
}

/// The repository's top folder: the nearest folder that holds a `.git` (file or folder).
fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|d| std::fs::symlink_metadata(d.join(".git")).is_ok())
        .map(Path::to_path_buf)
}

fn project_kind(db: &Connection, id: &str, root: &Path) -> Option<String> {
    pacer_canvas::files::index(root)
        .ok()
        .or_else(|| pacer_canvas::store::cached_index(db, id, "base"))?["kind"]
        .as_str()
        .map(str::to_owned)
}

async fn plan(
    ctx: &Ctx,
    id: &str,
    root: &Path,
    boards_in: &[String],
    requested: Option<&str>,
) -> Result<Plan, CoreError> {
    let workflow = build_workflow(ctx, requested)?;
    let mut boards: Vec<String> = vec![];
    for b in boards_in {
        if !boards.contains(b) {
            boards.push(b.clone());
        }
    }
    let db = pacer_canvas::store::db(ctx)?;
    let kind_id = project_kind(&db, id, root);
    let host = kinds::host(ctx);
    let kind = match &kind_id {
        Some(k) => kinds::kind_plugins(ctx, &host)?
            .iter()
            .map(|p| (p.id.clone(), kinds::describe(ctx, p)))
            .find(|(_, info)| info["kind"] == *k),
        None => None,
    };
    let Some((plugin, kind)) = kind else {
        return Err(invalid("this project names no canvas kind that a plugin offers, so there is no handoff to build from")
            .hint("pacer canvas kinds lists them"));
    };
    let kind_name = kind["kind"].as_str().unwrap_or_default().to_owned();
    if kind["enabled"] != true {
        return Err(conflict(format!("the canvas kind {kind_name} is off"))
            .hint(format!("Turn it on first: pacer canvas enable {kind_name}")));
    }
    let Some(handoff_tool) = kind["handoffTool"].as_str().map(str::to_owned) else {
        return Err(invalid(format!(
            "the canvas kind {kind_name} offers no handoff tool, so nothing can be built from its boards"
        )));
    };
    // Approval is the service's record of the person's act on the content the board has now.
    let state = pacer_canvas::scan::scan(ctx, &db, id)?;
    for board_id in &boards {
        let Some(board) = state["boards"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == *board_id && b["view"] == "base")
        else {
            return Err(not_found(format!("unknown board {board_id}")));
        };
        if board["status"] != "approved" {
            let note = board["status_note"]
                .as_str()
                .map_or(String::new(), |n| format!(": {n}"));
            return Err(conflict(format!(
                "board {board_id} is not approved (shown as {}{note})",
                board["status"].as_str().unwrap_or_default()
            ))
            .hint(format!("A person approves it first: pacer canvas board set {id} {board_id} --status approved")));
        }
    }
    let Some(repo) = git_toplevel(root) else {
        return Err(invalid(
            "the project folder is not inside a git repository, so a build run has no repository to work in",
        ));
    };
    let prefix = match root.strip_prefix(&repo) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => "..".to_owned(),
    };
    if prefix.starts_with("..") || (!prefix.is_empty() && !SAFE_PATH.is_match(&prefix)) {
        return Err(invalid(
            "the project folder is outside its repository or has an unusual name",
        ));
    }
    let repo_text = repo.to_string_lossy().into_owned();
    let base = {
        let (c, r, p) = (ctx.clone(), repo_text.clone(), prefix.clone());
        tokio::task::spawn_blocking(move || design_at_base(&c, &r, &p))
            .await
            .map_err(internal)??
    };
    // The handoff comes back unwritten: the run commits it on its own branch.
    let tools = Tools::new(Arc::clone(&host));
    let out = tools.call(ctx, &json!({"plugin": plugin, "tool": handoff_tool, "input": {"project": id, "boards": boards, "write": false}})).await?;
    let text = out["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if out["isError"] == true {
        return Err(conflict(format!(
            "the handoff did not run: {}",
            plain(&text, 600)
        )));
    }
    let (done_files, done_boards) = parse_handoff(&text, &boards)?;
    let files: Vec<(String, String)> = done_files
        .into_iter()
        .map(|(path, text)| {
            (
                if prefix.is_empty() {
                    path
                } else {
                    format!("{prefix}/{path}")
                },
                text,
            )
        })
        .collect();
    let handoff: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
    if handoff
        .iter()
        .any(|p| p == ".." || p.starts_with("../") || p.starts_with('/'))
    {
        return Err(bad("a file is outside the repository"));
    }
    if !PLUGIN_ID.is_match(&plugin)
        || !PROJECT_ID.is_match(id)
        || !TOOL_NAME.is_match(&handoff_tool)
    {
        return Err(conflict(
            "the project, plugin or handoff tool name is not valid",
        ));
    }
    let mut checks = vec![];
    for (board, hash, verify) in &done_boards {
        if !BOARD_ID.is_match(board) {
            return Err(bad("a board id is not valid"));
        }
        let short = &hash[..12];
        checks.push(if *verify {
            format!("- board {board} (content {short}): `pacer x {plugin} verify --project {id} --board {board} --url http://127.0.0.1:<port>/`")
        } else {
            format!("- board {board} (content {short}): the kind offers no check command; say so in your result")
        });
    }
    let name = plain(state["project"]["name"].as_str().unwrap_or_default(), 80);
    let mut lines = vec![
        format!(
            "Build the approved screens of the canvas project \"{name}\" ({id}) as the product's real UI. Boards: {}.",
            boards.join(", ")
        ),
        String::new(),
        "Read first (paths are relative to the repository):".to_owned(),
    ];
    lines.extend(handoff.iter().map(|p| format!("- {p}")));
    lines.extend([
        String::new(),
        "The .md file of each board is its build brief; the .accept.json file lists the measurable acceptance points. Do not edit the boards or the handoff files; if a board must change, say so in your result.".to_owned(),
        String::new(),
        "When a screen runs on this machine, check it against its board (replace <port> with the port you serve it on, on 127.0.0.1, [::1] or localhost):".to_owned(),
    ]);
    lines.extend(checks);
    lines.extend([
        String::new(),
        format!("A delegated agent may not hold the plugin tools. If you cannot run the check, do not skip it silently and do not claim the screen matches: report in your result that the check needs the planner or the person, with the board and the address the screen runs on. The handoff is on this run's branch only, so whoever runs the check from the person's checkout first writes it there (`pacer x {plugin} {handoff_tool} --project {id} --boards {}`), then runs the check.", boards.join(",")),
    ]);
    Ok(Plan {
        workflow,
        repo: repo_text,
        title: plain(
            &format!("Build {} from the handoff", boards.join(", ")),
            120,
        ),
        brief: lines.join("\n"),
        handoff,
        files,
        base,
        boards,
    })
}

/// Builds of one project, one at a time in this process: planning waits on git and the handoff
/// tool, so two submits would otherwise both find no run and both start one.
static BUILDING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

fn slot(project: &str) -> Arc<tokio::sync::Mutex<()>> {
    BUILDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(project.to_owned())
        .or_default()
        .clone()
}

/// A double submit: a run still going for the same repository, workflow and brief.
fn existing_run(ctx: &Ctx, plan: &Plan) -> Result<Option<String>, CoreError> {
    let id = plan
        .workflow
        .split('@')
        .next()
        .unwrap_or_default()
        .to_owned();
    pacer_workflow::defs::with_store(ctx, |db| {
        let mut st = db
            .prepare("SELECT id, workflow, repo, brief FROM workflow_runs WHERE status IN ('running', 'waiting') ORDER BY created_at, id")
            .map_err(internal)?;
        let rows = st
            .query_map(params![], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        Ok(rows
            .into_iter()
            .find(|r| r.1 == id && r.2 == plan.repo && r.3 == plan.brief)
            .map(|r| r.0))
    })
}

/// `canvas.kind.build`, after the caller and service checks.
pub(crate) async fn run(ctx: &Ctx, p: Value, runs: &dyn Runs) -> Result<Value, CoreError> {
    let id = p["id"].as_str().unwrap_or_default().to_owned();
    let (project_root, _) = crate::project_files(ctx, &id)?;
    let boards: Vec<String> = p["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_owned))
        .collect();
    let gate = slot(&id);
    let _turn = gate.lock().await;
    let plan = plan(ctx, &id, &project_root, &boards, p["workflow"].as_str()).await?;
    if let Some(first) = existing_run(ctx, &plan)? {
        return Ok(
            json!({"run": runs.row(ctx, &first)?, "workflow": plan.workflow, "boards": plan.boards, "handoff": plan.handoff}),
        );
    }
    let request = StartRequest {
        workflow: plan.workflow.clone(),
        repo: plan.repo.clone(),
        brief: plan.brief.clone(),
        title: Some(plan.title.clone()),
        seed: Some(seed::RunSeed {
            message: format!(
                "design: hand off {} for the build run",
                plan.boards.join(", ")
            ),
            files: plan.files.clone(),
            base_ref: plan.base.0.clone(),
            base_sha: plan.base.1.clone(),
        }),
    };
    let run = runs.start(ctx, request).await?;
    Ok(
        json!({"run": run, "workflow": plan.workflow, "boards": plan.boards, "handoff": plan.handoff}),
    )
}
