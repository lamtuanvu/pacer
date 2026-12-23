//! Starting a canvas kind's workflow for a brief (`canvas.kind.start`, `src/canvas/start.ts`): which
//! workflow, and which folder in the repository the run's project lives in. The workflow, its variant
//! counts and the kind's title come from the plugin's manifest; the folder is `<kind>/<slug>/`.
use crate::{Runs, StartRequest, err, internal, invalid, kinds, utf16, utf16_slice};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    path::Path,
    sync::{LazyLock, Mutex},
};

const SLUG_MAX: usize = 48;
pub(crate) const BRIEF_MAX: usize = 8000;

static FOLDER_LINE: LazyLock<Regex> = LazyLock::new(|| crate::regex(r"^Project folder: (\S+)/$"));
static QUOTE: LazyLock<Regex> = LazyLock::new(|| crate::regex(r"(?im)^([ \t]*)Project folder:"));

/// Folders chosen by starts whose run row is not written yet (`repo\0folder`).
static RESERVED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn reserved() -> std::sync::MutexGuard<'static, HashSet<String>> {
    RESERVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The title lowercased with every run of other characters turned into `-`, at most 48
/// characters; `fallback` when nothing is left.
pub fn slug_of(title: &str, fallback: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for c in title.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if dash && !slug.is_empty() {
                slug.push('-');
            }
            dash = false;
            slug.push(c);
        } else {
            dash = true;
        }
    }
    let slug: String = slug.chars().take(SLUG_MAX).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        fallback.to_owned()
    } else {
        slug.to_owned()
    }
}

/// The repository as one spelling: symlinks resolved, no trailing slash.
pub fn normal_repo(repo: &str) -> String {
    std::fs::canonicalize(repo).map_or_else(
        |_| {
            if repo.len() > 1 {
                repo.trim_end_matches('/').to_owned()
            } else {
                repo.to_owned()
            }
        },
        |p| p.to_string_lossy().into_owned(),
    )
}

/// Folders `<root>/<slug>` already in use in a repository: on disk, or named by the brief of a run
/// that will create one.
fn taken_folders(db: &Connection, repo: &str, root: &str) -> HashSet<String> {
    let mut taken = HashSet::new();
    if let Ok(entries) = std::fs::read_dir(Path::new(repo).join(root)) {
        taken.extend(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned()),
        );
    }
    if let Ok(mut st) = db.prepare("SELECT repo, brief FROM workflow_runs ORDER BY created_at, id")
        && let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (run_repo, brief) in rows.flatten() {
            if normal_repo(&run_repo) != repo {
                continue;
            }
            // Only the first line is ours: a brief's own words never claim a folder.
            let first = brief.split('\n').next().unwrap_or_default();
            if let Some(named) = FOLDER_LINE.captures(first).map(|c| c[1].to_owned())
                && let Some(rest) = named.strip_prefix(&format!("{root}/"))
            {
                taken.insert(rest.to_owned());
            }
        }
    }
    taken
}

/// `<root>/<slug>/` for the first free slug: the slug, then `-2`, `-3` and so on.
fn pick_folder(db: &Connection, repo: &str, root: &str, title: &str) -> String {
    let base = slug_of(title, root);
    let taken = taken_folders(db, repo, root);
    let mut slug = base.clone();
    let mut n = 2usize;
    let mut held = reserved();
    while taken.contains(&slug) || held.contains(&format!("{repo}\0{root}/{slug}")) {
        let tail = n.to_string();
        let keep: String = base.chars().take(SLUG_MAX - tail.len() - 1).collect();
        slug = format!("{}-{n}", keep.trim_end_matches('-'));
        n += 1;
    }
    held.insert(format!("{repo}\0{root}/{slug}"));
    format!("{root}/{slug}/")
}

/// Lets go of a folder reserved by `pick_folder` once the run that names it is recorded (or the
/// start failed).
pub(crate) fn release_folder(repo: &str, folder: &str) {
    reserved().remove(&format!(
        "{}\0{}",
        normal_repo(repo),
        folder.trim_end_matches('/')
    ));
}

pub(crate) struct Plan {
    pub kind: Value,
    pub plugin: String,
    pub workflow: String,
    pub variants: Value,
    pub folder: String,
    pub brief: String,
    pub repo: String,
}

/// The variant count asked for: the run input `variants`, a whole number among those the kind
/// offers (default: the kind's own workflow).
fn variants_of(info: &Value, inputs: &Map<String, Value>) -> Result<(String, Value), CoreError> {
    let title = info["title"].as_str().unwrap_or_default();
    let unknown: Vec<&str> = inputs
        .keys()
        .filter(|k| *k != "variants")
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(invalid(format!(
            "{title} takes no run input named {}",
            unknown.join(", ")
        ))
        .hint("inputs: variants"));
    }
    let offered = info["startVariants"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let base = info["startWorkflow"].as_str().unwrap_or_default();
    let mut counts: Vec<u64> = offered.keys().filter_map(|k| k.parse().ok()).collect();
    counts.sort_unstable();
    let default_count = counts
        .iter()
        .copied()
        .find(|c| offered.get(&c.to_string()).and_then(Value::as_str) == Some(base));
    let Some(asked) = inputs.get("variants") else {
        return Ok((
            base.to_owned(),
            default_count.map_or(Value::Null, |c| json!(c)),
        ));
    };
    let count = match asked {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < 1e15)
            .map(|f| f as i64),
        Value::String(s)
            if !s.trim().is_empty() && s.trim().bytes().all(|b| b.is_ascii_digit()) =>
        {
            s.trim().parse::<i64>().ok()
        }
        _ => None,
    };
    match count.and_then(|c| {
        offered
            .get(&c.to_string())
            .and_then(Value::as_str)
            .map(|w| (w.to_owned(), c))
    }) {
        Some((workflow, count)) => Ok((workflow, json!(count))),
        None => {
            let range = match (counts.first(), counts.last()) {
                (Some(a), Some(b)) => format!("{a} to {b}"),
                _ => "not offered here".into(),
            };
            Err(invalid(format!(
                "variants is {range}: {} is not a variant count {title} offers",
                serde_json::to_string(asked).unwrap_or_default()
            ))
            .hint("inputs: variants=2"))
        }
    }
}

/// Checks a start and names its workflow and folder; starts nothing.
pub(crate) fn plan(ctx: &Ctx, p: &Value) -> Result<Plan, CoreError> {
    pacer_workflow::defs::with_store(ctx, |db| plan_with(ctx, db, p))
}

fn plan_with(ctx: &Ctx, db: &Connection, p: &Value) -> Result<Plan, CoreError> {
    let host = kinds::host(ctx);
    let found = kinds::find(ctx, &host, p["kind"].as_str().unwrap_or_default())?;
    let info = kinds::describe(ctx, &found);
    let title = info["title"].as_str().unwrap_or_default().to_owned();
    let kind_id = info["kind"].as_str().unwrap_or_default().to_owned();
    if info["startWorkflow"].as_str().is_none() {
        return Err(invalid(format!("{title} has no workflow to start")));
    }
    if info["enabled"] != true {
        return Err(err(Code::NotAllowed, format!("Turn on {title} first"))
            .hint(format!("pacer canvas enable {kind_id}")));
    }
    let inputs = p["inputs"].as_object().cloned().unwrap_or_default();
    let (workflow, variants) = variants_of(&info, &inputs)?;
    let raw_repo = p["repo"].as_str().unwrap_or_default();
    if !Path::new(raw_repo).exists() {
        return Err(invalid(format!("the repository {raw_repo} does not exist")));
    }
    let repo = normal_repo(raw_repo);
    let brief_in = p["brief"].as_str().unwrap_or_default();
    let body = QUOTE
        .replace_all(brief_in, "${1}Project folder (quoted from the brief):")
        .into_owned();
    let folder_length = utf16(&format!(
        "Project folder: {kind_id}/{}/\n\n",
        "x".repeat(SLUG_MAX)
    ));
    if folder_length + utf16(&body) > BRIEF_MAX {
        return Err(invalid(format!(
            "the brief is at most {} characters",
            BRIEF_MAX - folder_length
        )));
    }
    let fallback = brief_in.split('\n').next().unwrap_or_default();
    let name = p["title"]
        .as_str()
        .map_or_else(|| utf16_slice(fallback, 120), str::to_owned);
    let folder = pick_folder(db, &repo, &kind_id, &name);
    let brief = format!("Project folder: {folder}\n\n{body}");
    if utf16(&brief) > BRIEF_MAX {
        release_folder(&repo, &folder);
        return Err(invalid(format!(
            "the brief is at most {} characters",
            BRIEF_MAX - (utf16(&brief) - utf16(&body))
        )));
    }
    Ok(Plan {
        kind: info,
        plugin: found.id,
        workflow,
        variants,
        folder,
        brief,
        repo,
    })
}

/// The id a canvas project is given: `cnv_` and ten base32 characters.
fn new_project_id() -> String {
    const BASE32: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let tail: String = (0..10)
        .map(|_| BASE32[(rand::random::<u8>() % 32) as usize] as char)
        .collect();
    format!("cnv_{tail}")
}

/// Where a project planned in `repo` at `folder` (relative, e.g. `design/sign-in/`) will live: its
/// base in the main checkout, as `(root, repo, relPath, commonDir)`. `None` outside git.
fn planned_place(repo: &str, folder: &str) -> Option<(String, String, String, String)> {
    let real = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.into());
    let mut top = None;
    for cur in real.ancestors() {
        if std::fs::symlink_metadata(cur.join(".git")).is_ok() {
            top = Some(cur.to_path_buf());
            break;
        }
    }
    let top = top?;
    let (_, _, common) = pacer_canvas::views::git(&top)?;
    let main =
        (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf))??;
    let main = std::fs::canonicalize(&main).unwrap_or(main);
    let joined = real.join(folder);
    let rel = joined
        .strip_prefix(&top)
        .ok()?
        .to_string_lossy()
        .trim_end_matches('/')
        .to_owned();
    if rel.is_empty() || rel.starts_with("..") {
        return None;
    }
    Some((
        main.join(&rel).to_string_lossy().into_owned(),
        main.to_string_lossy().into_owned(),
        rel,
        common.to_string_lossy().into_owned(),
    ))
}

/// `openProject` of `src/canvas/store.ts`: registers the planned folder, or finds the project that
/// already holds it.
fn open_project(
    ctx: &Ctx,
    db: &Connection,
    place: &(String, String, String, String),
    name: &str,
) -> Result<String, CoreError> {
    let (root, repo, rel, common) = place;
    let token = || {
        format!(
            "{:032x}{:032x}",
            rand::random::<u128>(),
            rand::random::<u128>()
        )
    };
    let existing: Option<(String, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT id, token, common_dir FROM canvas_projects WHERE common_dir = ? AND rel_path = ? ORDER BY opened_at, id LIMIT 1",
            params![common, rel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let existing = match existing {
        Some(found) => Some(found),
        None => db
            .query_row(
                "SELECT id, token, common_dir FROM canvas_projects WHERE root = ?",
                [root],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(internal)?,
    };
    let now = ctx.now * 1000.0;
    if let Some((id, tok, known)) = existing {
        if known.is_none() {
            db.execute(
                "UPDATE canvas_projects SET common_dir = ?, rel_path = ? WHERE id = ?",
                params![common, rel, id],
            )
            .map_err(internal)?;
        }
        if tok.as_deref().is_none_or(str::is_empty) {
            db.execute(
                "UPDATE canvas_projects SET token = ?, repo = ?, rel_path = ?, name = ?, opened_at = ? WHERE id = ?",
                params![token(), repo, rel, name, now, id],
            )
            .map_err(internal)?;
        }
        return Ok(id);
    }
    let id = new_project_id();
    db.execute(
        "INSERT INTO canvas_projects(id, root, repo, rel_path, name, token, rev, opened_at, index_error, common_dir) VALUES(?,?,?,?,?,?,0,?,NULL,?)",
        params![id, root, repo, rel, name, token(), now, common],
    )
    .map_err(internal)?;
    Ok(id)
}

/// Records that `run` was started for this project (`linkRunProject`).
pub(crate) fn link_run(
    ctx: &Ctx,
    db: &Connection,
    project: &str,
    run: &str,
) -> Result<(), CoreError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS canvas_run_projects(project_id TEXT NOT NULL, run_id TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, run_id))",
    )
    .map_err(internal)?;
    db.execute(
        "INSERT OR IGNORE INTO canvas_run_projects(project_id, run_id, at) VALUES(?,?,?)",
        params![project, run, ctx.now * 1000.0],
    )
    .map_err(internal)?;
    Ok(())
}

/// `canvas.kind.start`.
pub(crate) async fn run(ctx: &Ctx, p: Value, runs: &dyn Runs) -> Result<Value, CoreError> {
    let plan = plan(ctx, &p)?;
    // The kind may have been turned on in another process, whose sync of the plugin's workflows
    // ended with it: the service syncs them before it starts the run.
    let known = {
        let workflow = plan.workflow.clone();
        pacer_workflow::defs::with_store(ctx, |db| {
            let (id, version) = match workflow.rfind('@').filter(|at| *at > 0) {
                Some(at) => (
                    workflow[..at].to_owned(),
                    workflow[at + 1..].parse::<i64>().ok(),
                ),
                None => (workflow.clone(), None),
            };
            Ok(match version {
                Some(v) => pacer_workflow::defs::find(db, &id, v)?.is_some(),
                None => db
                    .query_row(
                        "SELECT 1 FROM workflow_defs WHERE id = ? LIMIT 1",
                        [&id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(internal)?
                    .is_some(),
            })
        })
        .inspect_err(|_| release_folder(&plan.repo, &plan.folder))?
    };
    if !known {
        let host = kinds::host(ctx);
        pacer_workflow::plugins::sync_plugin(ctx, &host, &plan.plugin).await;
    }
    let started = {
        let ctx = ctx.clone();
        let request = StartRequest {
            workflow: plan.workflow.clone(),
            repo: plan.repo.clone(),
            brief: plan.brief.clone(),
            title: p["title"].as_str().map(str::to_owned),
            seed: None,
        };
        let result = runs.start(&ctx, request).await;
        release_folder(&plan.repo, &plan.folder);
        result?
    };
    let run_id = started["id"].as_str().unwrap_or_default().to_owned();
    // The run's project is registered at once; the run is started, so a project that cannot be
    // registered is said in the activity log and never fails the call.
    let registered = (|| -> Result<(), CoreError> {
        if let Some(place) = planned_place(&plan.repo, &plan.folder) {
            let db = pacer_canvas::store::db(ctx)?;
            let name = p["title"].as_str().map_or_else(
                || {
                    plan.folder
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                },
                str::to_owned,
            );
            let id = open_project(ctx, &db, &place, &name)?;
            link_run(ctx, &db, &id, &run_id)?;
        }
        Ok(())
    })();
    if let Err(error) = registered {
        let text: String = error.message.chars().take(200).collect();
        let _ = pacer_store::activity::append_activity(
            ctx,
            json!({"kind": "config", "level": "warn", "repo": plan.repo, "text": format!(
                "run {run_id} started, but its canvas project {} could not be registered ({text}); open the folder with pacer canvas open once the run has written it",
                plan.folder)}),
        );
    }
    Ok(json!({
        "run_id": run_id,
        "run": started,
        "kind": plan.kind["kind"],
        "workflow": plan.workflow,
        "variants": plan.variants,
        "project_path": plan.folder,
    }))
}
