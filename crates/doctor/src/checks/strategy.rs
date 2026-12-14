//! Strategy, executor and agent-binary presence: the checks that need only the strategy file
//! and the PATH. Usage, login, model and planner reads are contributed by S1 and S2.
use crate::{env::DoctorEnv, model::Check, registry::DoctorCheck};
use pacer_config::strategy::{StrategyError, load_strategy};
use serde_json::Value;

pub struct StrategyChecks;

/// `binaryFor` (`src/engine/status.ts`).
fn binary_for(id: &str, via: Option<&str>) -> String {
    if via == Some("opencode") {
        return "opencode".into();
    }
    let agent = id.split(['#', '@']).next().unwrap_or(id);
    match agent {
        "claude-code" => "claude",
        "cursor" => "cursor-agent",
        other => other,
    }
    .to_owned()
}

impl DoctorCheck for StrategyChecks {
    fn id(&self) -> &'static str {
        "Strategy"
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let strategy = match load_strategy(&env.ctx.pacer_home) {
            Ok(strategy) => strategy,
            Err(error) => {
                let mut check =
                    Check::new("Strategy", crate::model::Level::Fail, error.to_string());
                if matches!(error, StrategyError::Missing(_)) {
                    check = check.fix("pacer init");
                }
                return vec![check];
            }
        };
        let mut checks = vec![Check::ok(
            "Strategy",
            strategy["name"].as_str().unwrap_or("default"),
        )];
        let planner = &strategy["planner"];
        let has_executor = strategy["runners"].as_object().is_some_and(|runners| {
            runners
                .values()
                .any(|r| !(r["agent"] == planner["agent"] && r["account"] == planner["account"]))
        });
        if !has_executor {
            checks.push(
                Check::warn("Executor", "no executor configured")
                    .fix("install an executor CLI such as codex, then run pacer init"),
            );
        }
        if let Some(providers) = strategy["providers"].as_object() {
            for (id, cfg) in providers {
                let bin = binary_for(id, cfg["via"].as_str());
                let installed = env.probes.which(&bin).is_some();
                let mut check = Check::new(
                    format!("Binary {id}"),
                    if installed {
                        crate::model::Level::Ok
                    } else {
                        crate::model::Level::Fail
                    },
                    if installed {
                        format!("{bin} installed")
                    } else {
                        format!("{bin} missing")
                    },
                );
                if !installed {
                    check = check.fix(format!("install {bin} or remove providers.{id}"));
                }
                checks.push(check);
            }
        }
        checks
    }
}

/// The planner's runner id (`formatRunnerId` of the planner pair).
pub fn planner_key(strategy: &Value) -> Option<String> {
    let planner = &strategy["planner"];
    strategy["runners"]
        .as_object()?
        .values()
        .find(|r| {
            r["agent"] == planner["agent"]
                && r["account"] == planner["account"]
                && r["host"].is_null()
        })
        .and_then(|r| r["id"].as_str())
        .map(str::to_owned)
        .or_else(|| planner["agent"].as_str().map(str::to_owned))
}

/// The planner's runner id and whether `agent.connect` can repair its folder, for the
/// report's `planner` and `repairAvailable`. Absent when the strategy cannot be read.
pub fn planner_target(env: &DoctorEnv) -> Option<(String, bool)> {
    let strategy: Value = load_strategy(&env.ctx.pacer_home).ok()?;
    let account = &strategy["accounts"][strategy["planner"]["account"].as_str()?];
    let repair = account["source"] == "default"
        || pacer_account_ops::account_folder(&env.ctx, account).is_some();
    Some((planner_key(&strategy)?, repair))
}
