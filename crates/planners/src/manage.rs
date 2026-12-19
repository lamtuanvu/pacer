//! Connecting and disconnecting a planner from a command (`pacer install|uninstall <planner>`,
//! the connect step of `pacer init|setup`): `installPlanner`, `uninstallPlanner`, `renderInstall`
//! and `renderUninstall` of `src/install/index.ts` and `uninstall.ts`.
use crate::target::StrategyTargets;
use pacer_agent_connect::{
    engine::ConnectOutcome,
    ops::{Registry, StandardTargets, Target, Targets, engine, plan_env},
    record::PlannerRecord,
};
use pacer_config::config_writes::parse_runner_ref;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use std::collections::BTreeMap;

pub const PLANNERS: [&str; 4] = ["claude-code", "codex", "cursor", "opencode"];

/// A planner as the command names it: `claude-code`, or `claude-code#work` with an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub agent: String,
    pub account: Option<String>,
}

impl Selection {
    /// `isPlanner` and `installTarget`: a local runner id of one of the four agents.
    pub fn parse(text: &str) -> Option<Self> {
        let (agent, account, host) = parse_runner_ref(text)?;
        (host.is_none() && PLANNERS.contains(&agent)).then(|| Self {
            agent: agent.to_string(),
            account: account.map(str::to_string),
        })
    }
}

fn target(ctx: &Ctx, selection: &Selection) -> Result<Target, CoreError> {
    match &selection.account {
        Some(account) => StrategyTargets::account(ctx, &selection.agent, account),
        None => StandardTargets.target(ctx, &selection.agent, false),
    }
}

/// Connect pacer to the agent: the same transaction as `agent.connect`, with the person's
/// command as the consent. `mcp` is `--mcp` / `--no-mcp`; without either the MCP entry is left as
/// it is and the agent CLI is never run.
pub fn install_planner(
    ctx: &Ctx,
    registry: &Registry,
    selection: &Selection,
    mcp: Option<bool>,
) -> Result<ConnectOutcome, CoreError> {
    let planner = registry.find(&selection.agent).ok_or_else(|| {
        CoreError::new(
            Code::PluginUnavailable,
            format!("planner plugin unavailable: {}", selection.agent),
        )
    })?;
    let target = target(ctx, selection)?;
    let mut env = plan_env(ctx, registry, &*planner, &target)?;
    env.mcp = mcp;
    if mcp.is_none() {
        env.binary = None;
    }
    engine(ctx, registry)?.connect(&*planner, env, true, None)
}

/// The record a selection names: the account's own key, the default record that belongs to that
/// account, or the account's key when neither exists yet.
pub fn record_key(
    manifest_records: &BTreeMap<String, PlannerRecord>,
    selection: &Selection,
) -> String {
    let Some(account) = &selection.account else {
        return selection.agent.clone();
    };
    let own = format!("{}#{account}", selection.agent);
    if manifest_records.contains_key(&own) {
        own
    } else if manifest_records
        .get(&selection.agent)
        .is_some_and(|r| r.account.as_deref() == Some(account))
    {
        selection.agent.clone()
    } else {
        own
    }
}

/// Undo a connect from its record. `None` when the planner is not connected.
pub fn uninstall_planner(
    ctx: &Ctx,
    registry: &Registry,
    selection: &Selection,
) -> Result<Option<pacer_agent_connect::engine::UninstallReport>, CoreError> {
    let planner = registry.find_for_removal(&selection.agent).ok_or_else(|| {
        CoreError::new(
            Code::PluginUnavailable,
            format!("planner plugin unavailable: {}", selection.agent),
        )
    })?;
    let engine = engine(ctx, registry)?;
    let records: BTreeMap<String, PlannerRecord> = engine
        .manifest()?
        .planners
        .keys()
        .filter_map(|key| Some((key.clone(), engine.record(key).ok().flatten()?)))
        .collect();
    let key = record_key(&records, selection);
    engine.disconnect(&*planner, &key)
}

/// What `pacer install` prints.
pub fn render_install(outcome: &ConnectOutcome) -> String {
    let mut lines: Vec<String> = if !outcome.installed.is_empty() {
        outcome
            .record
            .files
            .iter()
            .filter(|f| outcome.installed.contains(&f.path))
            .map(|f| {
                format!(
                    "{} {}{}",
                    f.action,
                    f.path,
                    f.backup
                        .as_ref()
                        .map_or(String::new(), |b| format!(" (backup: {b})"))
                )
            })
            .collect()
    } else if outcome
        .notes
        .iter()
        .any(|n| n.contains("MCP server") || n.contains("failed"))
    {
        vec![]
    } else {
        vec!["already installed, nothing changed".to_string()]
    };
    lines.extend(outcome.notes.iter().cloned());
    lines.push(format!(
        "Undo with: pacer uninstall {}",
        outcome.record.planner
    ));
    lines.join("\n")
}

/// What `pacer uninstall <planner>` prints.
pub fn render_uninstall(report: &pacer_agent_connect::engine::UninstallReport) -> String {
    report
        .restored
        .iter()
        .map(|p| format!("restored {p}"))
        .chain(report.removed.iter().map(|p| format!("removed {p}")))
        .chain(report.reverted.iter().map(|p| format!("reverted {p}")))
        .chain(report.notes.iter().cloned())
        .collect::<Vec<_>>()
        .join("\n")
}
