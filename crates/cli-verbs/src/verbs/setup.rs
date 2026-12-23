//! `pacer setup|init`, using the existing native init and planner transactions.
#![allow(clippy::result_large_err)]
use pacer_agent_connect::ops::Targets;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_planners::{
    manage::{PLANNERS, Selection},
    target::StrategyTargets,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
};

const USAGE: &str = "usage: pacer init [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]";

#[derive(Default)]
struct Flags {
    planner: Option<String>,
    agents: Option<Vec<String>>,
    yes: bool,
    service: bool,
    json: bool,
    no_dashboard: bool,
}
fn parse(args: &[String]) -> Result<Flags, String> {
    let mut flags = Flags::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--yes" => flags.yes = true,
            "--service" => flags.service = true,
            "--json" => flags.json = true,
            "--no-dashboard" => flags.no_dashboard = true,
            "--force" => {}
            "--planner" | "--agents" => {
                let value = it.next().filter(|s| !s.starts_with("--")).ok_or(USAGE)?;
                if arg == "--planner" {
                    if Selection::parse(value).is_none() {
                        return Err(format!("unknown planner; choose {}", PLANNERS.join(", ")));
                    }
                    flags.planner = Some(value.clone());
                } else {
                    let mut agents = Vec::new();
                    for id in value.split(',') {
                        if !PLANNERS.contains(&id) {
                            return Err(format!("unknown agent; choose {}", PLANNERS.join(", ")));
                        }
                        if !agents.iter().any(|s| s == id) {
                            agents.push(id.to_owned());
                        }
                    }
                    flags.agents = Some(agents);
                }
            }
            _ => return Err(USAGE.into()),
        }
    }
    Ok(flags)
}
fn question(text: &str) -> String {
    print!("{text}");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    answer.trim().to_owned()
}
fn agrees(text: &str, default: bool) -> bool {
    let reply = question(text).to_lowercase();
    matches!(reply.as_str(), "y" | "yes") || (default && reply.is_empty())
}
struct Effects;
impl pacer_config_ops::setup_effects::SetupEffects for Effects {
    fn call(&mut self, _: Value) -> OpFuture<'_> {
        Box::pin(async {
            Err(CoreError::new(
                Code::Unavailable,
                "Local model discovery requires the running service",
            ))
        })
    }
}

enum SetupError {
    Usage(&'static str),
    Operation(CoreError),
}
impl From<CoreError> for SetupError {
    fn from(error: CoreError) -> Self {
        Self::Operation(error)
    }
}
fn preview(
    ctx: &Ctx,
    registry: &pacer_agent_connect::ops::Registry,
    agent: &str,
) -> Result<Value, CoreError> {
    pacer_agent_connect::ops::run_effect(
        ctx,
        registry,
        &json!({"kind": "preview", "params": {"agent": agent}}),
    )
}
fn apply(ctx: &Ctx, flags: Flags) -> Result<Value, SetupError> {
    let tty = !flags.json && std::io::stdin().is_terminal();
    let path = ctx.env.get("PATH").map_or("", String::as_str);
    let detected: Vec<&str> = PLANNERS
        .into_iter()
        .filter(|id| {
            let bins: &[&str] = match *id {
                "claude-code" => &["claude"],
                "cursor" => &["cursor-agent", "cursor"],
                "codex" => &["codex"],
                _ => &["opencode"],
            };
            bins.iter()
                .any(|b| pacer_doctor::env::which_in(b, path).is_some())
        })
        .collect();
    if flags
        .agents
        .as_ref()
        .is_some_and(|ids| ids.iter().any(|id| !detected.contains(&id.as_str())))
    {
        return Err(SetupError::Usage("requested agent CLI is not on PATH"));
    }
    let strategy_path = ctx.pacer_home.join("strategy.yaml");
    let existing = if strategy_path.exists() {
        Some(
            pacer_config::strategy::load_strategy(&ctx.pacer_home)
                .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?,
        )
    } else {
        None
    };
    let chosen: Vec<&str> = detected
        .iter()
        .copied()
        .filter(|id| {
            flags
                .agents
                .as_ref()
                .is_none_or(|ids| ids.iter().any(|a| a == id))
        })
        .collect();
    // As TypeScript, every agent is previewed before anything is asked or written: one that no
    // planner plugin serves refuses the setup with the strategy and the login service untouched.
    let registry = pacer_planner_host::cli::registry(ctx)?;
    for agent in &chosen {
        preview(ctx, &registry, agent)?;
    }
    // Read here too: a manifest with a record that cannot be parsed refuses the setup while nothing
    // is written yet. The loop below reads it again, after `setup.init`.
    pacer_doctor::manifest::read(ctx).map_err(|e| CoreError::new(Code::InvalidInput, e))?;
    let current = existing.as_ref().map(pacer_engine_planner);
    let mut planner = flags.planner.clone().or(current).unwrap_or_else(|| {
        detected
            .first()
            .copied()
            .unwrap_or("claude-code")
            .to_owned()
    });
    if flags.planner.is_none() && tty && detected.len() > 1 {
        let current_agent = planner
            .split('#')
            .next()
            .unwrap_or("claude-code")
            .to_owned();
        let mut detected = detected.clone();
        if !detected.contains(&current_agent.as_str()) {
            detected.push(&current_agent);
        }
        let choices = detected
            .iter()
            .enumerate()
            .map(|(i, id)| format!("{}. {id}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        let default = detected
            .iter()
            .position(|id| *id == current_agent)
            .unwrap_or(0);
        let answer = question(&format!(
            "Choose planner:\n{choices}\nPlanner [{}]: ",
            default + 1
        ));
        planner = if answer.is_empty() {
            detected[default].to_string()
        } else {
            numeric_choice(&answer)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| detected.get(n))
                .ok_or_else(|| SetupError::Usage("invalid planner choice"))?
                .to_string()
        };
    }
    if let Some(strategy) = &existing {
        let mut selection = Selection::parse(&planner)
            .ok_or_else(|| CoreError::new(Code::InvalidInput, "unknown planner"))?;
        let kind = match selection.agent.as_str() {
            "claude-code" => "claude",
            "opencode" => "endpoint",
            agent => agent,
        };
        let choices: Vec<&str> = strategy["accounts"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, account)| {
                account["kind"] == kind
                    && (account["source"] != "orca"
                        || StrategyTargets::account(ctx, &selection.agent, name).is_ok())
            })
            .map(|(name, _)| name.as_str())
            .collect();
        if flags.planner.is_none() && tty && choices.len() > 1 {
            let default = choices
                .iter()
                .position(|name| {
                    Some(*name)
                        == selection.account.as_deref().or_else(|| {
                            if strategy["planner"]["agent"] == selection.agent {
                                strategy["planner"]["account"].as_str()
                            } else {
                                default_account(strategy, &selection.agent)
                            }
                        })
                })
                .unwrap_or(0);
            let text = choices
                .iter()
                .enumerate()
                .map(|(i, name)| format!("{}. {name}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            let answer = question(&format!(
                "Choose planner account for {}:\n{text}\nAccount [{}]: ",
                selection.agent,
                default + 1
            ));
            let index = if answer.is_empty() {
                default
            } else {
                numeric_choice(&answer)
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .filter(|n| *n < choices.len())
                    .ok_or_else(|| SetupError::Usage("invalid planner account choice"))?
            };
            selection.account = Some(choices[index].to_owned());
        } else if selection.account.is_none()
            && flags.planner.is_none()
            && strategy["planner"]["agent"] == selection.agent
        {
            selection.account = strategy["planner"]["account"].as_str().map(str::to_owned);
        }
        if selection.account.is_none()
            && flags.planner.is_none()
            && choices.len() == 1
            && default_account(strategy, &selection.agent).is_none()
        {
            selection.account = Some(choices[0].to_owned());
        }
        planner = normalized_planner(strategy, &selection);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let init = runtime.block_on(pacer_config_ops::setup_effects::call(
        ctx,
        "setup.init",
        json!({"planner": planner}),
        false,
        &mut Effects,
    ))?;
    let mut service = pacer_install::service::status_brief(&ctx.env).0;
    if !service
        && (flags.yes
            || flags.service
            || (tty && agrees("Run pacer in the background at login? [Y/n] ", true)))
    {
        let exe =
            std::env::current_exe().map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
        let setup = pacer_install::service::Setup::from_env(&ctx.env, &exe)
            .map_err(|e| CoreError::new(Code::Unavailable, e))?;
        setup
            .service()
            .install(false)
            .map_err(|e| CoreError::new(Code::Unavailable, e.to_string()))?;
        pacer_install::owner::claim_cli_ownership(
            &setup.guard,
            &setup.roots,
            &exe,
            ctx.now.max(0.0) as u64,
        )
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
        service = true;
    }
    let mut agents = Vec::new();
    for agent in chosen {
        let name = match agent {
            "claude-code" => "Claude Code",
            "codex" => "Codex",
            "cursor" => "Cursor",
            _ => "OpenCode",
        };
        let mut selection = Selection::parse(agent)
            .ok_or_else(|| CoreError::new(Code::InvalidInput, "unknown agent"))?;
        if planner.split('#').next() == Some(agent) {
            selection = Selection::parse(&planner)
                .ok_or_else(|| CoreError::new(Code::InvalidInput, "unknown planner"))?;
        }
        let records =
            pacer_doctor::manifest::read(ctx).map_err(|e| CoreError::new(Code::InvalidInput, e))?;
        let target = match &selection.account {
            Some(account) => StrategyTargets::account(ctx, agent, account)?,
            None => StrategyTargets::default().target(ctx, agent, false)?,
        };
        let key = target.key;
        let installed = records.iter().any(|(k, _)| k == &key);
        // Again: the folder follows the planner account the strategy names now.
        let preview = preview(ctx, &registry, agent)?;
        if tty && !installed {
            println!(
                "{name}:\n{}\nUndo: pacer uninstall {key}\nNo MCP servers will be added.",
                preview["files"]
            );
        }
        let consent = !installed
            && (flags.yes
                || (!tty && flags.agents.is_some())
                || (tty && agrees(&format!("Connect {name}? [y/N] "), false)));
        let connected = installed || consent;
        if consent && !installed {
            pacer_planners::manage::install_planner(ctx, &registry, &selection, Some(false))?;
        }
        agents.push(json!({"id": agent, "name": name, "installed": connected, "files": preview["files"], "undo": format!("pacer uninstall {agent}"), "status": if installed {"already connected"} else if connected {"connected"} else {"skipped"}}));
    }
    let policy = pacer_setup::policy::summary(ctx)?;
    Ok(
        json!({"policy": policy, "planner": planner, "strategy": init["strategy"], "service": service, "agents": agents, "applied": true, "migration": []}),
    )
}
// TypeScript accepts decimal prompt choices only (not Rust's optional `+`).
fn numeric_choice(answer: &str) -> Result<usize, std::num::ParseIntError> {
    if answer.bytes().all(|b| b.is_ascii_digit()) {
        answer.parse()
    } else {
        "".parse()
    }
}
fn default_account<'a>(strategy: &'a Value, agent: &str) -> Option<&'a str> {
    if agent != "opencode" {
        return pacer_config::config_writes::default_account(strategy, agent);
    }
    let mut accounts = strategy["accounts"]
        .as_object()?
        .values()
        .filter(|a| a["kind"] == "endpoint" && a["home"].is_null() && a["orcaAccount"].is_null());
    let account = accounts.next()?["name"].as_str()?;
    accounts.next().is_none().then_some(account)
}
fn normalized_planner(strategy: &Value, selection: &Selection) -> String {
    match selection.account.as_deref() {
        Some(account) if Some(account) != default_account(strategy, &selection.agent) => {
            format!("{}#{account}", selection.agent)
        }
        _ => selection.agent.clone(),
    }
}
fn pacer_engine_planner(strategy: &Value) -> String {
    normalized_planner(
        strategy,
        &Selection {
            agent: strategy["planner"]["agent"]
                .as_str()
                .unwrap_or("claude-code")
                .to_owned(),
            account: strategy["planner"]["account"].as_str().map(str::to_owned),
        },
    )
}

pub fn run(args: &[String], env: &HashMap<String, String>) -> i32 {
    if args == ["--help"] || args == ["-h"] {
        println!("{USAGE}");
        return 0;
    }
    let flags = match parse(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let json = flags.json;
    let tty = !json && std::io::stdin().is_terminal();
    let mut ctx = Ctx::from_env();
    ctx.env = env.clone();
    if pacer_doctor::ops::executor_session(&ctx) {
        eprintln!(
            "pacer: PACER_ROLE=executor: running pacer setup rewrites real agent folders; run it outside a delegated task."
        );
        return 2;
    }
    match apply(&ctx, flags) {
        Ok(result) => {
            if json {
                println!("{result}");
            } else {
                println!(
                    "✓ Planner: {}\n✓ Strategy: {}\nSetup: planner {}; strategy ready; login service {}.\nNext:\n  Ask your planner for some work and it will delegate.\n  pacer open — watch work and budgets\n  pacer doctor — check your setup",
                    result["planner"].as_str().unwrap_or(""),
                    result["strategy"].as_str().unwrap_or(""),
                    result["planner"].as_str().unwrap_or(""),
                    if result["service"] == true {
                        "installed"
                    } else {
                        "skipped"
                    }
                );
            }
            if tty {
                offer_first_delegation(env);
            }
            0
        }
        Err(error) => {
            let (code, message) = match &error {
                SetupError::Usage(message) => (2, *message),
                SetupError::Operation(error) => (1, error.message.as_str()),
            };
            eprintln!("pacer init: {message}");
            code
        }
    }
}

/// Best-effort final offer: requires the running service, as in the TypeScript command.
fn offer_first_delegation(env: &HashMap<String, String>) {
    let cli_env = crate::env::CliEnv::from_vars(env.clone());
    let client = match crate::client::connect(&cli_env, "setup.check", Default::default()) {
        Ok(client) if client.kind() == crate::client::Kind::Http => client,
        _ => {
            println!("Try a first delegation later: pacer open.");
            return;
        }
    };
    let result = (|| {
        let checklist = client.call("setup.check", json!({}))?;
        let rows = checklist["items"].as_array().cloned().unwrap_or_default();
        let done = |id: &str| {
            rows.iter()
                .any(|row| row["id"] == id && row["status"] == "done")
        };
        if done("executor") && !done("first") {
            if agrees(
                "Try a first delegation now? It runs a tiny docs task in a scratch repo. [Y/n] ",
                true,
            ) {
                let task = client.call("onboarding.try", json!({}))?;
                println!(
                    "Started {} on {}. Review it with: pacer review {} (or in pacer open)",
                    task["task_id"].as_str().unwrap_or(""),
                    task["executor"].as_str().unwrap_or(""),
                    task["task_id"].as_str().unwrap_or("")
                );
            } else {
                client.call("onboarding.skip", json!({}))?;
            }
        }
        Ok::<_, crate::error::CliError>(())
    })();
    if let Err(error) = result {
        println!("First delegation not started: {}", error.message);
    }
}
