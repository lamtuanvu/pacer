//! The native `agent.preview|connect|undo|disconnect` effects: what the TypeScript core ran for
//! an admitted request (`src/core/setup.ts`), over the compiled-in planners.
//!
//! The parameters were already admitted by `pacer_install::agent_ops` (caller refusals and the
//! schema). The planners crate supplies the four compiled-in adapters; requests that need an
//! external provider or plugin-owned skill discovery retain the core path during coexistence.
use crate::engine::{Engine, Planner, Preview, which};
use crate::fsio::Fs;
use crate::plan::{Mode, PlanEnv, PlanSkill};
use crate::{conflict, fsx::shell_command};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_install::{agent_ops::AgentEffects, guard::Guard};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Where one connect writes for an agent: the folder, the manifest key and the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub folder: PathBuf,
    /// Where skills go when it is not `folder` (Codex with `CODEX_HOME`).
    pub skill_folder: Option<PathBuf>,
    /// The key of the install record: `claude-code`, or `claude-code#work`.
    pub key: String,
    pub account: Option<String>,
    /// The account's config variable (`CLAUDE_CONFIG_DIR`), for agent commands.
    pub config_env: Option<BTreeMap<String, String>>,
}

/// The plugin skills a connect installs, the names it holds in place and what the collector says
/// about the skills it left out (shown with the connect's notes).
#[derive(Clone, Default)]
pub struct SkillList {
    pub skills: Vec<PlanSkill>,
    pub keep: Vec<String>,
    pub notes: Vec<String>,
}

/// Chooses what a connect targets. The standard targets are the agents' own folders; the
/// planners crate adds the strategy's planner account.
pub trait Targets: Send + Sync {
    /// `strict` is a connect: an account that cannot be used is an error. A preview and an undo
    /// fall back to the agent's own folder.
    fn target(&self, ctx: &Ctx, agent: &str, strict: bool) -> Result<Target, CoreError>;
    /// Folders beyond the standard four that recovery and undo may touch (every account folder).
    fn roots(&self, _ctx: &Ctx) -> Vec<PathBuf> {
        vec![]
    }
    /// Exact files outside the folders that an interrupted transaction may have touched (the
    /// status line script of the planner's Claude settings).
    fn sources(&self, _ctx: &Ctx) -> Vec<PathBuf> {
        vec![]
    }
    /// Whether a root must never be trusted: credential stores and pacer's own state.
    fn private(&self, _ctx: &Ctx, _path: &Path) -> bool {
        false
    }
    /// The skills of enabled plugins; `None` when they cannot be collected (nothing is written
    /// or removed).
    fn skills(&self, _ctx: &Ctx) -> Option<SkillList> {
        None
    }
}

fn env_path(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    ctx.env
        .get(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The agent's own configuration folder (`src/install/index.ts`): the home folders, and the
/// OpenCode folder under `XDG_CONFIG_HOME`. `CLAUDE_CONFIG_DIR` names an account's folder, never
/// the default one.
pub fn default_folder(ctx: &Ctx, agent: &str) -> PathBuf {
    match agent {
        "claude-code" => ctx.home.join(".claude"),
        "codex" => ctx.home.join(".codex"),
        "cursor" => ctx.home.join(".cursor"),
        _ => env_path(ctx, "XDG_CONFIG_HOME")
            .unwrap_or_else(|| ctx.home.join(".config"))
            .join("opencode"),
    }
}

/// The skill folder an agent uses without an account: Codex follows `CODEX_HOME`.
pub fn default_skill_folder(ctx: &Ctx, agent: &str) -> Option<PathBuf> {
    (agent == "codex")
        .then(|| env_path(ctx, "CODEX_HOME"))
        .flatten()
}

pub struct StandardTargets;

impl Targets for StandardTargets {
    fn target(&self, ctx: &Ctx, agent: &str, _strict: bool) -> Result<Target, CoreError> {
        Ok(Target {
            folder: default_folder(ctx, agent),
            skill_folder: default_skill_folder(ctx, agent),
            key: agent.to_string(),
            account: None,
            config_env: None,
        })
    }
}

/// Planners that are not compiled in: the planner plugins installed from outside (A14).
pub trait PlannerSource: Send + Sync {
    /// A planner for `agent` when an enabled provider serves it.
    fn find(&self, agent: &str) -> Option<Arc<dyn Planner>>;
}

/// The compiled-in planners and how they choose their target.
pub struct Registry {
    planners: Vec<Arc<dyn Planner>>,
    targets: Arc<dyn Targets>,
    external: Option<Arc<dyn PlannerSource>>,
    /// Planners that only undo files, for an agent nobody serves now (`prepareMissing`).
    generic: Vec<Arc<dyn Planner>>,
}

impl Registry {
    pub fn new(planners: Vec<Arc<dyn Planner>>) -> Self {
        Self::with_targets(planners, Arc::new(StandardTargets))
    }

    pub fn with_targets(planners: Vec<Arc<dyn Planner>>, targets: Arc<dyn Targets>) -> Self {
        Self {
            planners,
            targets,
            external: None,
            generic: vec![],
        }
    }

    /// Adds the installed providers, and the file-only planners that remove what a missing
    /// provider installed.
    pub fn with_external(
        mut self,
        external: Arc<dyn PlannerSource>,
        generic: Vec<Arc<dyn Planner>>,
    ) -> Self {
        self.external = Some(external);
        self.generic = generic;
        self
    }

    /// The canonical planner first, then an installed provider (`registry.find` of TypeScript,
    /// the bundle preferred).
    pub fn find(&self, agent: &str) -> Option<Arc<dyn Planner>> {
        self.planners
            .iter()
            .find(|p| p.agent() == agent)
            .cloned()
            .or_else(|| self.external.as_ref()?.find(agent))
    }

    /// As [`Registry::find`], then the file-only planner: undoing a connect needs no plugin.
    pub fn find_for_removal(&self, agent: &str) -> Option<Arc<dyn Planner>> {
        self.find(agent)
            .or_else(|| self.generic.iter().find(|p| p.agent() == agent).cloned())
    }

    pub fn targets(&self) -> &dyn Targets {
        &*self.targets
    }
}

/// The (device, inode) of a path, following links; `None` when it does not exist.
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Whether two paths are the same file or folder, by (device, inode).
pub fn same_file(a: &Path, b: &Path) -> bool {
    identity(a).is_some() && identity(a) == identity(b)
}

/// Whether `path` is `root` or lies under it, by file identity: any alias of `root` (the macOS
/// data-volume path, a symlinked directory) matches, not only its spelling.
pub fn inside_by_identity(path: &Path, root: &Path) -> bool {
    let Some(want) = identity(root) else {
        return false;
    };
    path.ancestors().any(|a| identity(a) == Some(want))
}

/// A root an environment variable or a strategy supplies: absolute, no `..`, and not `/`, the
/// home folder, an ancestor of the home folder or of the data home, which would put every file in
/// reach of an undo. Compared by name and by file identity, so an alias of any of them is refused.
pub fn acceptable_root(path: &Path, home: &Path, pacer_home: &Path) -> bool {
    let ancestor_of = |of: &Path| {
        of.starts_with(path)
            || identity(path).is_some_and(|id| of.ancestors().any(|a| identity(a) == Some(id)))
    };
    path.is_absolute()
        && path.parent().is_some()
        && !ancestor_of(home)
        && !ancestor_of(pacer_home)
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

/// Every folder recovery of an interrupted transaction may touch: the standard agent homes,
/// `CODEX_HOME`, and the roots the targets add (the strategy's account folders).
pub fn trusted_roots(ctx: &Ctx, targets: &dyn Targets) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["claude-code", "codex", "cursor", "opencode"]
        .iter()
        .map(|a| default_folder(ctx, a))
        .chain(env_path(ctx, "CODEX_HOME"))
        .chain(targets.roots(ctx))
        .filter(|p| acceptable_root(p, &ctx.home, &ctx.pacer_home) && !targets.private(ctx, p))
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// The guard for this process: off only for the installed pacer acting on the account's own
/// roots (the service and the CLI of a real install), the real-install guard for anything else.
fn write_guard(ctx: &Ctx) -> Result<Guard, CoreError> {
    let denied = |e: String| CoreError::new(Code::CapabilityDenied, e);
    let exe = std::env::current_exe().map_err(|e| denied(e.to_string()))?;
    let mut env = ctx.env.clone();
    env.insert("HOME".into(), ctx.home.to_string_lossy().into_owned());
    env.insert(
        "PACER_HOME".into(),
        ctx.pacer_home.to_string_lossy().into_owned(),
    );
    pacer_install::engine_guard(&env, &exe).map_err(denied)
}

/// The file layer under the install guard, with the roots the targets trust.
pub fn fs_for(ctx: &Ctx, targets: &dyn Targets) -> Result<Fs, CoreError> {
    let guard = write_guard(ctx)?;
    let roots = trusted_roots(ctx, targets);
    let fs = Fs::new(guard, ctx.pacer_home.clone(), roots);
    for file in targets.sources(ctx) {
        fs.allow_file(&file);
    }
    Ok(fs)
}

pub fn engine(ctx: &Ctx, registry: &Registry) -> Result<Engine, CoreError> {
    let fs = fs_for(ctx, registry.targets())?;
    let runner = crate::plan::ProcessRunner {
        cwd: Some(ctx.home.clone()),
    };
    let mut engine = Engine::new(fs, Box::new(runner));
    engine.search_path = ctx.env.get("PATH").cloned().unwrap_or_default();
    engine.home = ctx.home.to_string_lossy().into_owned();
    Ok(engine)
}

pub fn pacer_argv(ctx: &Ctx) -> Result<Vec<String>, CoreError> {
    if let Some(bin) = ctx.env.get("PACER_BIN").filter(|b| !b.is_empty()) {
        return Ok(vec![bin.clone()]);
    }
    let exe = std::env::current_exe().map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let argv = vec![exe.to_string_lossy().into_owned()];
    if !pacer_install::installed_identity(&exe, &ctx.home) {
        return Err(CoreError::new(
            Code::Internal,
            format!(
                "Refusing to install command {}: it is not the installed pacer; set PACER_BIN to a stable pacer executable.",
                shell_command(&argv)
            ),
        ));
    }
    Ok(argv)
}

pub fn plan_env(
    ctx: &Ctx,
    registry: &Registry,
    planner: &dyn Planner,
    target: &Target,
) -> Result<PlanEnv, CoreError> {
    let skills = registry.targets().skills(ctx);
    // The agent CLI is looked up for a connect that may run it, as `installViaPlugin` does.
    let binary = planner
        .command_binaries()
        .first()
        .and_then(|name| which(name, ctx.env.get("PATH").map_or("", String::as_str)));
    let (skills, skills_keep, skill_notes) = match skills {
        Some(list) => (Some(list.skills), list.keep, list.notes),
        None => (None, vec![], vec![]),
    };
    let text = |p: &PathBuf| p.to_string_lossy().into_owned();
    Ok(PlanEnv {
        process_env: ctx
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        home: text(&ctx.home),
        binary,
        skills,
        skills_keep,
        skill_notes,
        now: ctx.now.floor() as i64,
        pacer_argv: pacer_argv(ctx)?,
        mcp: Some(false),
        folder: Some(text(&target.folder)),
        skill_folder: target.skill_folder.as_ref().map(text),
        planner_account: target.account.clone(),
        planner_key: target.key.clone(),
        config_env: target.config_env.clone(),
        mode: Mode::Connect,
        prepare_only: false,
    })
}

const NOTES: [(&str, &str); 5] = [
    ("create", "Pacer adds this file."),
    ("update", "Pacer updates its entries and keeps your edits."),
    (
        "restore",
        "Changed outside pacer; restored to the installed version",
    ),
    ("unchanged", "Matches the installed version"),
    ("kept", "Yours. Pacer never edits it"),
];

fn preview_json(p: &Preview) -> Value {
    let note = |c: &str| {
        NOTES
            .iter()
            .find(|(k, _)| *k == c)
            .map_or(NOTES[1].1, |(_, n)| n)
    };
    let mut out = json!({
        "agent": p.agent,
        "files": p.files,
        "changes": p.changes.iter().map(|c| json!({"path": c.path, "change": c.change, "note": note(c.change)})).collect::<Vec<_>>(),
        "undo": p.undo,
    });
    if let Some(d) = &p.detail {
        out["detail"] = d.clone();
    }
    out["revision"] = json!(p.revision);
    if let Some((revision, at, files)) = &p.undo_snapshot {
        out["undoSnapshot"] = json!({
            "revision": revision,
            "at": at,
            "files": files.iter().map(|(path, change)| json!({"path": path, "change": change})).collect::<Vec<_>>(),
        });
    }
    out
}

/// Runs one effect request: `{"kind": "preview|connect|undo|disconnect", "params": {...}}`.
pub fn run_effect(ctx: &Ctx, registry: &Registry, request: &Value) -> Result<Value, CoreError> {
    let kind = request
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let agent = params
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let found = if matches!(kind, "undo" | "disconnect") {
        registry.find_for_removal(agent)
    } else {
        registry.find(agent)
    };
    let planner = found.ok_or_else(|| {
        if kind == "undo" {
            // The consent and revision checks of `agentUndo` come before any record lookup.
            if params.get("consent").and_then(Value::as_bool) != Some(true) {
                return CoreError::new(Code::NotAllowed, "undoing a repair requires consent").hint(
                    "Review that pacer will restore the previous copies, then pass consent: true",
                );
            }
            if params
                .get("preview_revision")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                return CoreError::new(Code::Conflict, "The undo target changed after preview")
                    .hint("Review a fresh repair preview before undoing.");
            }
            // Undoing a repair needs no plugin: with no planner to serve the agent there is no
            // record to restore, which `setup.agentUndo` words as `not_found`.
            return CoreError::new(
                Code::NotFound,
                format!("No pacer repair is recorded for {agent}"),
            )
            .hint("Connect the agent first, then undo a repair from Diagnostics.");
        }
        CoreError::new(
            Code::PluginUnavailable,
            format!("planner plugin unavailable: {agent}"),
        )
    })?;
    let consent = params.get("consent").and_then(Value::as_bool) == Some(true);
    let revision = params.get("preview_revision").and_then(Value::as_str);
    let engine = engine(ctx, registry)?;
    let target = registry.targets().target(ctx, agent, kind == "connect")?;
    let env = plan_env(ctx, registry, &*planner, &target)?;
    let now = env.now;
    match kind {
        "preview" => Ok(preview_json(&engine.preview(&*planner, &env)?)),
        "connect" => {
            let r = engine.connect(&*planner, env, consent, revision)?;
            let mut undo = json!({"available": r.undo.available});
            if let Some(v) = &r.undo.revision {
                undo["revision"] = json!(v);
            }
            if let Some(v) = &r.undo.reason {
                undo["reason"] = json!(v);
            }
            Ok(json!({"installed": r.installed, "undo": undo}))
        }
        "undo" => {
            let r = engine.undo(agent, &env.planner_key, now, consent, revision)?;
            Ok(
                json!({"restored": r.restored, "removed": r.removed, "reverted": r.reverted, "kept": r.kept}),
            )
        }
        "disconnect" => {
            // Every record of the agent: the default one and each account's (`claude-code#work`).
            // Each is handled on its own: one that cannot be removed (an account taken out of
            // strategy.yaml leaves a record outside the agent's folders) is reported and the
            // others are still removed.
            let mut removed: Vec<String> = Vec::new();
            let mut records: Vec<String> = Vec::new();
            let mut failed: Vec<Value> = Vec::new();
            let mut first_error: Option<CoreError> = None;
            for key in engine.keys_of(agent)? {
                match engine.disconnect(&*planner, &key) {
                    Ok(Some(r)) => {
                        records.push(key);
                        removed.extend(r.removed.into_iter().chain(r.restored).chain(r.reverted));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        failed.push(json!({"record": key, "message": e.message}));
                        first_error.get_or_insert(e);
                    }
                }
            }
            if records.is_empty()
                && let Some(e) = first_error
            {
                return Err(e);
            }
            let mut out = json!({"removed": removed});
            if !records.is_empty() {
                out["records"] = json!(records);
            }
            if !failed.is_empty() {
                out["failed"] = json!(failed);
            }
            Ok(out)
        }
        other => Err(conflict(format!("unknown agent effect: {other}"))),
    }
}

/// The effects bridge answered in this process.
pub struct NativeEffects {
    pub ctx: Ctx,
    pub registry: Arc<Registry>,
}

impl AgentEffects for NativeEffects {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        let (ctx, registry) = (self.ctx.clone(), Arc::clone(&self.registry));
        Box::pin(async move {
            tokio::task::spawn_blocking(move || run_effect(&ctx, &registry, &request))
                .await
                .map_err(|e| CoreError::new(Code::Internal, format!("agent effect failed: {e}")))?
        })
    }
}
