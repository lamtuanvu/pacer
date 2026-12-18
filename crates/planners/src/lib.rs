//! The four compiled-in planners (S4.4): what pacer writes into Claude Code, Codex, Cursor and
//! OpenCode, built on the `pacer-agent-connect` engine. Byte for byte the TypeScript planners
//! of `plugins/pacer-planners`; golden fixtures in `test/fixtures/planners` record their output.
//!
//! Pacer never reads or copies another tool's credentials: the planners touch only the files
//! they list, and the snapshots the engine keeps are never logged or returned.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

pub mod check;
pub mod claude;
pub mod codex;
pub mod cursor;
pub mod detect;
pub mod external;
pub mod js;
pub mod lease;
pub mod manage;
pub mod mcp;
pub mod opencode;
pub mod reconcile;
pub mod skill;
pub mod skill_sources;
pub mod target;
pub mod text;

use pacer_agent_connect::{
    engine::{Planner, PreviewFiles},
    fsio::Fs,
    ops::Registry,
    plan::{CommandRunner, Plan, PlanEnv},
};
use pacer_foundation::api::CoreError;
use std::sync::Arc;

pub struct ClaudeCode;
pub struct Codex;
pub struct Cursor;
pub struct OpenCode;

impl Planner for ClaudeCode {
    fn agent(&self) -> &str {
        "claude-code"
    }
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        claude::plan(plan)
    }
    fn preview_files(&self, env: &PlanEnv, fs: &Fs) -> Result<PreviewFiles, CoreError> {
        claude::preview(env, fs)
    }
    fn command_binaries(&self) -> Vec<String> {
        vec!["claude".into()]
    }
    fn undo_command(
        &self,
        argv: &[String],
        env: &std::collections::BTreeMap<String, String>,
        runner: &dyn CommandRunner,
        notes: &mut Vec<String>,
    ) -> bool {
        claude::undo_command(argv, env, runner, notes)
            .unwrap_or_else(|| runner.run(argv, env).is_ok_and(|r| r.code == 0))
    }
    fn config_variable(&self) -> Option<&str> {
        Some("CLAUDE_CONFIG_DIR")
    }
}

impl Planner for Codex {
    fn agent(&self) -> &str {
        "codex"
    }
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        codex::plan(plan)
    }
    fn preview_files(&self, env: &PlanEnv, _fs: &Fs) -> Result<PreviewFiles, CoreError> {
        Ok(codex::preview(env))
    }
    fn config_variable(&self) -> Option<&str> {
        Some("CODEX_HOME")
    }
}

impl Planner for Cursor {
    fn agent(&self) -> &str {
        "cursor"
    }
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        cursor::plan(plan)
    }
    fn preview_files(&self, env: &PlanEnv, _fs: &Fs) -> Result<PreviewFiles, CoreError> {
        Ok(cursor::preview(env))
    }
}

impl Planner for OpenCode {
    fn agent(&self) -> &str {
        "opencode"
    }
    fn plan(&self, plan: &mut Plan) -> Result<(), CoreError> {
        opencode::plan(plan)
    }
    fn preview_files(&self, env: &PlanEnv, _fs: &Fs) -> Result<PreviewFiles, CoreError> {
        Ok(opencode::preview(env))
    }
}

/// The planners, with the strategy's planner account as the connect target.
pub fn planners() -> Vec<Arc<dyn Planner>> {
    vec![
        Arc::new(ClaudeCode),
        Arc::new(Codex),
        Arc::new(Cursor),
        Arc::new(OpenCode),
    ]
}

pub fn registry() -> Registry {
    registry_with(None)
}

/// Whether the canonical `pacer-planners` bundle is on (`plugins.disabled` does not hold it).
pub fn bundle_enabled(ctx: &pacer_foundation::Ctx) -> Result<bool, CoreError> {
    let config = pacer_plugin_ops::public_config(ctx)?;
    Ok(!config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == "pacer-planners")))
}

/// The registry of a process that runs no plugin host (the CLI): the bundle while it is on, and
/// with it off no planner at all, so an install or uninstall answers `planner plugin unavailable`
/// as TypeScript does with no provider. Never the bundle's layout when the person disabled it.
pub fn registry_for_process(ctx: &pacer_foundation::Ctx) -> Result<Registry, CoreError> {
    Ok(registry_for(ctx, None, bundle_enabled(ctx)?, None))
}

/// The registry with the enabled plugins' skills from `skills` (none: no plugin skill is written
/// or retired).
pub fn registry_with(skills: Option<Arc<dyn skill_sources::SkillSources>>) -> Registry {
    Registry::with_targets(planners(), Arc::new(target::StrategyTargets { skills }))
}

/// The registry for one request: the compiled-in planners while their bundle is on, then the
/// installed planner plugins `lane` reaches (`registry.find` of TypeScript: the bundle first).
/// With the bundle off the compiled-in planners remain only to undo files.
pub fn registry_for(
    ctx: &pacer_foundation::Ctx,
    skills: Option<Arc<dyn skill_sources::SkillSources>>,
    bundle: bool,
    lane: Option<Arc<dyn crate::lease::ProviderLane>>,
) -> Registry {
    let targets: Arc<dyn pacer_agent_connect::ops::Targets> =
        Arc::new(target::StrategyTargets { skills });
    let registry =
        Registry::with_targets(if bundle { planners() } else { vec![] }, targets.clone());
    let generic: Vec<Arc<dyn Planner>> = if bundle {
        vec![]
    } else {
        planners()
            .into_iter()
            .map(|p| Arc::new(crate::lease::FilesOnly(p)) as Arc<dyn Planner>)
            .collect()
    };
    match lane {
        Some(lane) => registry.with_external(
            Arc::new(external::Providers {
                ctx: ctx.clone(),
                lane,
                targets,
            }),
            generic,
        ),
        None => registry.with_external(Arc::new(NoProviders), generic),
    }
}

struct NoProviders;
impl pacer_agent_connect::ops::PlannerSource for NoProviders {
    fn find(&self, _: &str) -> Option<Arc<dyn Planner>> {
        None
    }
}

/// Whether this build serves `agent` natively.
pub fn has_planner(agent: &str) -> bool {
    matches!(agent, "claude-code" | "codex" | "cursor" | "opencode")
}
