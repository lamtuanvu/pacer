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
pub mod js;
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

/// The registry with the enabled plugins' skills from `skills` (none: no plugin skill is written
/// or retired).
pub fn registry_with(skills: Option<Arc<dyn skill_sources::SkillSources>>) -> Registry {
    Registry::with_targets(planners(), Arc::new(target::StrategyTargets { skills }))
}

/// Whether this build serves `agent` natively.
pub fn has_planner(agent: &str) -> bool {
    matches!(agent, "claude-code" | "codex" | "cursor" | "opencode")
}
