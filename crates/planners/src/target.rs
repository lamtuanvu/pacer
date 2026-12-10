//! Which folder, account and manifest key a connect uses: the strategy's planner account when
//! the agent is the planner (`plannerTarget`, `installPlanner`), else the agent's own folder.
use crate::claude;
use pacer_agent_connect::ops::{StandardTargets, Target, Targets};
use pacer_config::model::Strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// `allowedPair`: the account kind an agent can use.
fn allowed_pair(agent: &str, kind: &str) -> bool {
    matches!(
        (agent, kind),
        ("claude-code", "claude")
            | ("codex", "codex")
            | ("cursor", "cursor")
            | ("opencode", "endpoint")
    )
}

fn invalid(message: String) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub struct StrategyTargets;

impl StrategyTargets {
    fn strategy(ctx: &Ctx) -> Option<Strategy> {
        Strategy::load(&ctx.pacer_home).ok()
    }
}

impl Targets for StrategyTargets {
    fn target(&self, ctx: &Ctx, agent: &str, strict: bool) -> Result<Target, CoreError> {
        let standard = StandardTargets.target(ctx, agent, strict)?;
        let Some(strategy) = Self::strategy(ctx) else {
            return Ok(standard);
        };
        if strategy.planner.agent != agent {
            return Ok(standard);
        }
        let name = strategy.planner.account.as_str();
        let account: Option<&Value> = strategy.value().get("accounts").and_then(|a| a.get(name));
        let kind = account
            .and_then(|a| a.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let usable = account.filter(|_| allowed_pair(agent, kind));
        let folder = usable.and_then(|a| pacer_account_ops::account_folder(ctx, a));
        if strict {
            let Some(account) = usable else {
                return Err(invalid(format!("invalid planner account: {name}")));
            };
            if account.get("source").and_then(Value::as_str) == Some("orca") && folder.is_none() {
                return Err(invalid(format!("account folder not found: {name}")));
            }
        }
        let default_source = usable
            .and_then(|a| a.get("source"))
            .and_then(Value::as_str)
            .is_none_or(|s| s == "default");
        let config_env = folder.as_ref().and_then(|folder| {
            let variable = match agent {
                "claude-code" => "CLAUDE_CONFIG_DIR",
                "codex" => "CODEX_HOME",
                _ => return None,
            };
            Some(BTreeMap::from([(
                variable.to_string(),
                folder.to_string_lossy().into_owned(),
            )]))
        });
        Ok(Target {
            skill_folder: folder.clone().or(standard.skill_folder),
            folder: folder.unwrap_or(standard.folder),
            key: if default_source || usable.is_none() {
                agent.to_string()
            } else {
                format!("{agent}#{name}")
            },
            account: usable.map(|_| name.to_string()),
            config_env,
        })
    }

    fn roots(&self, ctx: &Ctx) -> Vec<PathBuf> {
        let Some(strategy) = Self::strategy(ctx) else {
            return vec![];
        };
        strategy
            .value()
            .get("accounts")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(_, account)| pacer_account_ops::account_folder(ctx, account))
            .collect()
    }

    fn sources(&self, ctx: &Ctx) -> Vec<PathBuf> {
        let home = ctx.home.to_string_lossy();
        let mut folders = vec![pacer_agent_connect::ops::default_folder(ctx, "claude-code")];
        if let Some(strategy) = Self::strategy(ctx) {
            let accounts = strategy.value().get("accounts").and_then(Value::as_object);
            for (_, account) in accounts.into_iter().flatten() {
                if account.get("kind").and_then(Value::as_str) == Some("claude")
                    && let Some(folder) = pacer_account_ops::account_folder(ctx, account)
                {
                    folders.push(folder);
                }
            }
        }
        let mut out: Vec<PathBuf> = folders
            .iter()
            .filter_map(|f| claude::statusline_source(&home, &ctx.pacer_home, &f.to_string_lossy()))
            .map(PathBuf::from)
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn private(&self, ctx: &Ctx, path: &Path) -> bool {
        claude::private_path(&ctx.home.to_string_lossy(), &ctx.pacer_home, path)
    }
}
