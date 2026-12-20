//! Canvas kinds (`src/canvas/kinds.ts`): what a plugin's `canvasCheck` contribution names, and the
//! one step that turns one on. The core names no kind; every id, title and tool comes from a plugin
//! manifest, bundled or from a folder, because both come through the host's snapshot.
//!
//! Turning a kind on is the person's single consent: it enables the plugin (the grant), lets planner
//! sessions list its tools and run its commands, and (in the TypeScript core) installs its skills
//! into each connected harness. The native door does the first two; the skill files reach the
//! harnesses with the next planner apply (see `docs/testing/m3-n6b-divergences.md`).
use crate::{conflict, err, not_found};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::{mutations::MutationOperations, tool_consent};
use pacer_plugin_registry::{Host, HostConfig, NativeRuntime};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

/// A plugin that offers a canvas kind, as the host snapshot holds it.
#[derive(Clone)]
pub struct KindPlugin {
    pub id: String,
    pub manifest: Value,
    pub state: String,
}

const ENABLED_STATES: [&str; 4] = ["idle", "starting", "ready", "failing"];

/// The host that owns plugin children when this process serves, else one that reads the disk.
pub fn host(ctx: &Ctx) -> Arc<Host> {
    pacer_plugin_registry::serving_host()
        .unwrap_or_else(|| Host::disk_only(HostConfig::from_ctx(ctx, None, false)))
}

/// Every plugin with a `canvasCheck` contribution that is not refused, by id.
pub fn kind_plugins(ctx: &Ctx, host: &Host) -> Result<Vec<KindPlugin>, CoreError> {
    let mut out: Vec<KindPlugin> = host
        .snapshot(ctx)?
        .into_iter()
        .filter(|entry| entry.state != "refused")
        .filter_map(|entry| {
            let manifest = entry.manifest?;
            manifest["contributes"]["canvasCheck"]
                .is_object()
                .then_some(KindPlugin {
                    id: entry.id,
                    manifest,
                    state: entry.state,
                })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// `installedSkillName`.
fn installed_skill_name(plugin: &str, name: &str) -> String {
    if name == plugin {
        plugin.to_owned()
    } else {
        format!("{plugin}-{name}")
    }
}

fn install_records(ctx: &Ctx) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(ctx.pacer_home.join("install-manifest.json")).ok()?).ok()
}

fn skill_installed(ctx: &Ctx, installed: &str) -> bool {
    let suffix = format!("/skills/{installed}/SKILL.md");
    install_records(ctx)
        .and_then(|m| m["planners"].as_object().cloned())
        .is_some_and(|planners| {
            planners.values().any(|record| {
                record["files"].as_array().is_some_and(|files| {
                    files
                        .iter()
                        .any(|f| f["path"].as_str().is_some_and(|p| p.ends_with(&suffix)))
                })
            })
        })
}

/// The pacer skill's folder in each connected harness, from which a plugin skill's place follows.
fn harness_skill_files(ctx: &Ctx, installed: &str) -> Vec<Value> {
    let Some(planners) = install_records(ctx).and_then(|m| m["planners"].as_object().cloned())
    else {
        return vec![];
    };
    planners
        .iter()
        .filter_map(|(harness, record)| {
            let own = record["files"].as_array()?.iter().find_map(|f| {
                f["path"]
                    .as_str()
                    .filter(|p| p.ends_with("/skills/pacer/SKILL.md"))
            })?;
            let base = own.strip_suffix("/skills/pacer/SKILL.md")?;
            Some(json!({"harness": harness, "file": format!("{base}/skills/{installed}/SKILL.md")}))
        })
        .collect()
}

fn names(manifest: &Value, point: &str) -> Vec<String> {
    manifest["contributes"][point]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str().map(str::to_owned))
        .collect()
}

fn mcp_names(plugin: &str, manifest: &Value) -> Vec<String> {
    names(manifest, "mcpTools")
        .into_iter()
        .map(|tool| format!("plugin__{plugin}__{tool}"))
        .collect()
}

fn skill_names(manifest: &Value) -> Vec<String> {
    manifest["contributes"]["agentSkill"]["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["name"].as_str().map(str::to_owned))
        .collect()
}

/// `describe`: the kind as listed.
pub fn describe(ctx: &Ctx, plugin: &KindPlugin) -> Value {
    let kind = &plugin.manifest["contributes"]["canvasCheck"]["kind"];
    let enabled = ENABLED_STATES.contains(&plugin.state.as_str())
        && tool_consent::planner_plugins(ctx).contains(&plugin.id);
    let mut out = json!({
        "kind": kind["id"],
        "title": kind["title"],
        "plugin": plugin.id,
        "state": plugin.state,
        "enabled": enabled,
        "tools": if enabled { mcp_names(&plugin.id, &plugin.manifest) } else { vec![] },
        "commands": if enabled { names(&plugin.manifest, "commands") } else { vec![] },
        "skills": skill_names(&plugin.manifest).iter().map(|name| {
            let installed = installed_skill_name(&plugin.id, name);
            json!({"name": installed, "installed": skill_installed(ctx, &installed)})
        }).collect::<Vec<_>>(),
    });
    for key in ["startWorkflow", "startVariants", "handoffTool"] {
        if !kind[key].is_null() && kind[key] != json!(false) && kind[key] != json!("") {
            out[key] = kind[key].clone();
        }
    }
    out
}

/// `listKinds`.
pub fn list(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    Ok(kind_plugins(ctx, &host(ctx))?
        .iter()
        .map(|p| describe(ctx, p))
        .collect())
}

fn plugin_id_ok(value: &str) -> bool {
    (2..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !value.starts_with('-')
}

/// `find`: the plugin that offers `kind` (the first by id when two do, as for checks).
pub fn find(ctx: &Ctx, host: &Host, kind: &str) -> Result<KindPlugin, CoreError> {
    if !plugin_id_ok(kind) {
        return Err(err(
            Code::InvalidInput,
            "a kind is 2-64 lowercase letters, digits and hyphens",
        ));
    }
    kind_plugins(ctx, host)?
        .into_iter()
        .find(|p| p.manifest["contributes"]["canvasCheck"]["kind"]["id"] == kind)
        .ok_or_else(|| {
            not_found(format!("no plugin offers the canvas kind {kind}"))
                .hint("pacer canvas kinds lists them")
        })
}

/// The absolute folder a project's design system source lives in (`linkedSourcePath`), or `None`.
fn linked_source(root: &str, repo: Option<&str>) -> Option<String> {
    let repo = std::fs::canonicalize(repo?).ok()?;
    let root = std::fs::canonicalize(root).ok()?;
    let index = pacer_canvas::files::index(&root).ok()?;
    let source = index["system"]["source"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))?;
    let path = Path::new(source);
    let below = if path.is_absolute() {
        path.strip_prefix(&repo).ok()?.to_owned()
    } else {
        path.to_owned()
    };
    let mut parts: Vec<&std::ffi::OsStr> = vec![];
    for part in below.components() {
        match part {
            std::path::Component::Normal(p) => parts.push(p),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let target =
        std::fs::canonicalize(parts.iter().fold(repo.clone(), |p, part| p.join(part))).ok()?;
    (target != repo && target.starts_with(&repo)).then(|| target.to_string_lossy().into_owned())
}

/// `previewKind`: what turning the kind on would do, changing nothing.
pub fn preview(ctx: &Ctx, kind: &str) -> Result<Value, CoreError> {
    let host = host(ctx);
    let plugin = find(ctx, &host, kind)?;
    let mut out = describe(ctx, &plugin);
    let db = pacer_canvas::store::db(ctx)?;
    let mut st = db
        .prepare(
            "SELECT root,repo FROM canvas_projects WHERE token IS NOT NULL ORDER BY opened_at,id",
        )
        .map_err(crate::internal)?;
    let projects: Vec<(String, Option<String>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(crate::internal)?
        .collect::<Result<_, _>>()
        .map_err(crate::internal)?;
    let mut linked: Vec<String> = vec![];
    for (root, repo) in &projects {
        if let Some(path) = linked_source(root, repo.as_deref())
            && !linked.contains(&path)
        {
            linked.push(path);
        }
    }
    let m = &plugin.manifest;
    out["applied"] = json!(false);
    out["will"] = json!({
        "capabilities": m["capabilities"].as_array().into_iter().flatten().filter_map(|c| c["name"].as_str()).collect::<Vec<_>>(),
        "tools": mcp_names(&plugin.id, m),
        "commands": names(m, "commands"),
        "folders": {
            "projects": projects.iter().map(|p| p.0.clone()).collect::<Vec<_>>(),
            "linkedSources": linked,
            "note": "Its tools read and write only inside registered canvas project folders, and read the design system sources they link. An agent working in a worktree reaches only the projects inside it. Its tools can also load pages on this computer's own loopback addresses (127.0.0.1, ::1, localhost) and show their text and pictures to the agent.",
        },
        "harnessFiles": skill_names(m).iter().flat_map(|s| harness_skill_files(ctx, &installed_skill_name(&plugin.id, s))).collect::<Vec<_>>(),
    });
    Ok(out)
}

/// Turning the plugin off goes through the plugin operations, so the crash window and the workflow
/// pages follow as they do for `plugin.disable`. (Enabling does not use this: `enable` calls
/// `enable_for_kind`, which lets a plugin that is off by default through.)
async fn plugin_operation(
    ctx: &Ctx,
    host: &Arc<Host>,
    op: &str,
    params: Value,
) -> Result<Value, CoreError> {
    let mut runtime = NativeRuntime::new(Arc::clone(host));
    MutationOperations::default()
        .call(ctx, &mut runtime, op, params)
        .await
}

fn after(
    ctx: &Ctx,
    host: &Arc<Host>,
    op: &'static str,
    id: &str,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let (ctx, host, id) = (ctx.clone(), Arc::clone(host), id.to_owned());
    async move {
        pacer_workflow::plugins::after_plugin_operation(&ctx, &host, op, &id).await;
    }
}

/// Workflow syncs a kind enable started; aborted at shutdown (`abort_workflow_tasks`).
static TASKS: std::sync::LazyLock<std::sync::Mutex<tokio::task::JoinSet<()>>> =
    std::sync::LazyLock::new(Default::default);

fn track(task: impl std::future::Future<Output = ()> + Send + 'static) {
    let mut tasks = TASKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while tasks.try_join_next().is_some() {}
    tasks.spawn(task);
}

/// Stops the workflow syncs a kind enable started (service shutdown).
pub fn abort_workflow_tasks() {
    TASKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .abort_all();
}

fn publish(ctx: &Ctx) {
    match pacer_store::publish_config_change(ctx, "plugins") {
        Ok(report) => report
            .errors
            .iter()
            .for_each(|e| eprintln!("pacer: config publication failed: {e}")),
        Err(e) => eprintln!("pacer: config publication failed: {e}"),
    }
}

fn change(ctx: &Ctx, host: &Host, plugin: &str, result: &Value) -> Result<Value, CoreError> {
    let kind = kind_plugins(ctx, host)?
        .iter()
        .find(|p| p.id == plugin)
        .map(|p| describe(ctx, p))
        .ok_or_else(|| conflict(format!("plugin {plugin} is no longer listed")))?;
    Ok(json!({
        "applied": true,
        "kind": kind,
        "skillNotes": if result["skillNotes"].is_array() { result["skillNotes"].clone() } else { json!([]) },
    }))
}

/// `enableKind`: enabling first, so a first grant (which clears the tool opt-in) comes before the opt-in.
pub async fn enable(ctx: &Ctx, kind: &str) -> Result<Value, CoreError> {
    let host = host(ctx);
    let plugin = find(ctx, &host, kind)?;
    let result = MutationOperations::default()
        .enable_for_kind(ctx, &mut NativeRuntime::new(Arc::clone(&host)), &plugin.id)
        .await?;
    tool_consent::set_planner(ctx, &plugin.id, true)?;
    // The plugin's workflows are paged in the background, as TypeScript's `syncWorkflows` and the
    // public `plugin.enable` do: the answer does not wait for the plugin. Tracked, so shutdown
    // can abort it.
    track(after(ctx, &host, "plugin.enable", &plugin.id));
    publish(ctx);
    change(ctx, &host, &plugin.id, &result)
}

/// `disableKind`: the opt-in first, so a planner never lists tools of a plugin that is stopping.
pub async fn disable(ctx: &Ctx, kind: &str) -> Result<Value, CoreError> {
    let host = host(ctx);
    let plugin = find(ctx, &host, kind)?;
    tool_consent::set_planner(ctx, &plugin.id, false)?;
    let result = plugin_operation(ctx, &host, "plugin.disable", json!({"id": plugin.id})).await?;
    after(ctx, &host, "plugin.disable", &plugin.id).await;
    publish(ctx);
    change(ctx, &host, &plugin.id, &result)
}
