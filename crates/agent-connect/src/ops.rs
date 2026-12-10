//! The native `agent.preview|connect|undo|disconnect` effects: what the TypeScript core ran for
//! an admitted request (`src/core/setup.ts`), over the compiled-in planners.
//!
//! The parameters were already admitted by `pacer_install::agent_ops` (caller refusals and the
//! schema). The planner registry is empty in a release build until S4.4 adds the four real
//! adapters; a request for an agent without a planner stays with the core.
use crate::engine::{Engine, Planner, Preview};
use crate::fsio::Fs;
use crate::plan::{Mode, PlanEnv};
use crate::{conflict, fsx::shell_command};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_install::{agent_ops::AgentEffects, guard::Guard};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

/// The compiled-in planners.
pub struct Registry {
    planners: Vec<Arc<dyn Planner>>,
}

impl Registry {
    pub fn new(planners: Vec<Arc<dyn Planner>>) -> Self {
        Self { planners }
    }

    pub fn builtin() -> Self {
        #[cfg(any(test, feature = "test-seams"))]
        return Self::new(vec![Arc::new(crate::reference::ReferencePlanner)]);
        #[cfg(not(any(test, feature = "test-seams")))]
        Self::new(vec![])
    }

    pub fn find(&self, agent: &str) -> Option<Arc<dyn Planner>> {
        self.planners.iter().find(|p| p.agent() == agent).cloned()
    }
}

/// Whether this build can answer `agent` natively.
pub fn has_planner(agent: &str) -> bool {
    Registry::builtin().find(agent).is_some()
}

fn env_path(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    ctx.env
        .get(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The agent's standard configuration folder.
pub fn default_folder(ctx: &Ctx, agent: &str) -> PathBuf {
    match agent {
        "claude-code" => {
            env_path(ctx, "CLAUDE_CONFIG_DIR").unwrap_or_else(|| ctx.home.join(".claude"))
        }
        "codex" => env_path(ctx, "CODEX_HOME").unwrap_or_else(|| ctx.home.join(".codex")),
        "cursor" => ctx.home.join(".cursor"),
        _ => env_path(ctx, "XDG_CONFIG_HOME")
            .unwrap_or_else(|| ctx.home.join(".config"))
            .join("opencode"),
    }
}

/// Every standard agent folder: recovery of an interrupted transaction may touch any of them.
fn trusted_roots(ctx: &Ctx) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["claude-code", "codex", "cursor", "opencode"]
        .iter()
        .map(|a| default_folder(ctx, a))
        .collect();
    roots.push(ctx.home.join(".claude"));
    roots.push(ctx.home.join(".codex"));
    roots.sort();
    roots.dedup();
    roots
}

pub fn engine(ctx: &Ctx) -> Result<Engine, CoreError> {
    let guard = Guard::from_env(&ctx.env)
        .map_err(|e| CoreError::new(Code::CapabilityDenied, e.to_string()))?;
    let fs = Fs::new(guard, ctx.pacer_home.clone(), trusted_roots(ctx));
    let mut engine = Engine::new(fs, Box::new(crate::plan::ProcessRunner));
    engine.search_path = ctx.env.get("PATH").cloned().unwrap_or_default();
    engine.home = ctx.home.to_string_lossy().into_owned();
    Ok(engine)
}

fn pacer_argv(ctx: &Ctx) -> Result<Vec<String>, CoreError> {
    if let Some(bin) = ctx.env.get("PACER_BIN").filter(|b| !b.is_empty()) {
        return Ok(vec![bin.clone()]);
    }
    let exe = std::env::current_exe().map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let argv = vec![exe.to_string_lossy().into_owned()];
    if argv.iter().any(|a| a.contains("/.worktrees/")) {
        return Err(CoreError::new(
            Code::Internal,
            format!(
                "Refusing to install transient worktree command {}; set PACER_BIN to a stable pacer executable.",
                shell_command(&argv)
            ),
        ));
    }
    Ok(argv)
}

fn plan_env(ctx: &Ctx, agent: &str) -> Result<PlanEnv, CoreError> {
    let folder = default_folder(ctx, agent);
    Ok(PlanEnv {
        now: ctx.now.floor() as i64,
        pacer_argv: pacer_argv(ctx)?,
        mcp: Some(false),
        folder: Some(folder.to_string_lossy().into_owned()),
        planner_key: agent.to_string(),
        mode: Mode::Connect,
        ..PlanEnv::default()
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
    let planner = registry.find(agent).ok_or_else(|| {
        CoreError::new(
            Code::PluginUnavailable,
            format!("planner plugin unavailable: {agent}"),
        )
    })?;
    let consent = params.get("consent").and_then(Value::as_bool) == Some(true);
    let revision = params.get("preview_revision").and_then(Value::as_str);
    let engine = engine(ctx)?;
    let env = plan_env(ctx, agent)?;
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
            let removed = match engine.disconnect(&*planner, &env.planner_key)? {
                Some(r) => r
                    .removed
                    .into_iter()
                    .chain(r.restored)
                    .chain(r.reverted)
                    .collect(),
                None => vec![],
            };
            Ok(json!({"removed": removed}))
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
