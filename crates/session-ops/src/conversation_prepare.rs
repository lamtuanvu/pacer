//! Repository and configured account preparation for attended conversations.
#![allow(clippy::result_large_err)]
use crate::{
    conversation::{internal, invalid, refused, text},
    conversation_launch,
};
use pacer_config::strategy::load_strategy;
use pacer_exec::{
    env::executor_env,
    login_env::{LoginEnv, TerminalEnv},
};
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};

pub(crate) async fn command(
    argv: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<String, CoreError> {
    let mut child = tokio::process::Command::new(&argv[0]);
    child
        .args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), child.output())
        .await
        .map_err(|_| invalid("Session preparation timed out"))?
        .map_err(|_| invalid("Session command is unavailable"))?;
    if !output.status.success() {
        return Err(invalid("Session command failed"));
    }
    if output.stdout.len() > 4 * 1024 * 1024 {
        return Err(invalid("Session command output is too large"));
    }
    String::from_utf8(output.stdout).map_err(|_| invalid("Session command output is not UTF-8"))
}

pub(crate) async fn git(ctx: &Ctx, repo: &Path, args: &[&str]) -> Result<String, CoreError> {
    let mut argv = vec!["git".into(), "-C".into(), repo.display().to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    command(
        &argv,
        repo,
        &ctx.env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
    .await
}

/// The fixed refusal for an account whose folder Orca owned.
pub(crate) const ORCA_RETIRED: &str =
    "Orca accounts are retired; choose an executor with a local account or an endpoint";

pub(crate) struct Executor {
    pub agent: String,
    pub binary: String,
    pub model: Option<String>,
    pub env: BTreeMap<String, String>,
    pub umask: Option<String>,
    pub keep_color: Vec<String>,
    pub account_key: String,
}

/// Planner decision R4: preserve legacy rows, bind keyed resumes to their account.
/// RUST-7 deviation: TypeScript conversation resume has no stored-key comparison.
pub(crate) fn check_resume_account(record: &Value, executor: &Executor) -> Result<(), CoreError> {
    if record["conversation"]["accountKey"]
        .as_str()
        .filter(|key| !key.is_empty())
        .is_some_and(|key| key != executor.account_key)
    {
        return Err(refused(
            "The session account changed; restore the original account configuration before resuming",
        ));
    }
    Ok(())
}

/// What [`executor`] is asked for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Need {
    /// Whether the executor can be used: no endpoint key is read (`providerEnv(.., {probe})`).
    Probe,
    /// The environment of a process about to start.
    Launch,
}

/// Runs `work`, which waits for a plugin, without holding a thread the plugin's own call needs.
fn blocking<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// `runnerEnv` of an endpoint account: its rendered `opencode.json` and its key, which the
/// terminal host hands to the agent's process alone (SEC-2). The key is read first, so a missing one is what a launch reports.
/// While `pacer-endpoints` is off an installed endpoint plugin names the settings, and the agent reads a
/// private checked copy of the configuration it wrote, as a task's does.
fn endpoint_env(
    ctx: &Ctx,
    name: &str,
    accounts: &Value,
) -> Result<BTreeMap<String, String>, CoreError> {
    let keys = pacer_endpoints::KeyStore::from_ctx(ctx);
    let missing = || refused(format!("Key missing for endpoint {name}"));
    if let Some(source) = accounts[name]["connection"]["key"].as_str()
        && !keys.has(name, source).map_err(internal)?
    {
        return Err(missing());
    }
    let launch = match pacer_plugin_ops::bundled::require(
        ctx,
        "pacer-endpoints",
        pacer_plugin_ops::bundled::NO_ENDPOINTS,
    ) {
        Ok(()) => pacer_endpoints::launch_env(ctx, &keys, Some(name)).map_err(|e| match e {
            pacer_endpoints::EndpointError::KeyMissing(_) => missing(),
            other => refused(other.to_string()),
        })?,
        Err(off) => {
            let plugin = pacer_endpoints::plugin::standing_in(ctx, off)?;
            blocking(|| plugin.launch_env(ctx, &keys, accounts, name))?
        }
    };
    let mut env = launch.secrets_for_frame();
    env.extend(launch.env);
    Ok(env)
}

pub(crate) fn executor(
    ctx: &Ctx,
    id: &str,
    workspace: &Path,
    need: Need,
) -> Result<Executor, CoreError> {
    use sha2::{Digest, Sha256};
    let strategy = load_strategy(&ctx.pacer_home).map_err(internal)?;
    let runner = pacer_lifecycle::resolve_runner(&strategy, id)
        .ok_or_else(|| refused("Choose a configured interactive executor"))?;
    if runner
        .get("host")
        .is_some_and(|h| !h.is_null() && h != "local")
    {
        return Err(refused("Interactive remote sessions are not supported."));
    }
    let agent = text(runner, "agent");
    let bin = match agent {
        "claude-code" => "claude",
        "codex" => "codex",
        "opencode" => "opencode",
        _ => {
            return Err(refused(
                "Interactive sessions are not implemented for this agent.",
            ));
        }
    };
    let account = &strategy["accounts"][text(runner, "account")];
    if account.is_null() {
        return Err(refused("Session account is not configured"));
    }
    // Orca accounts are retired: never fall back to the default native account instead.
    if account["source"] == "orca" {
        return Err(refused(ORCA_RETIRED));
    }
    let connection = account["connection"].is_object();
    let mut account_env = BTreeMap::new();
    if let Some(home) = account["home"].as_str().filter(|_| !connection) {
        let home = if home == "~" {
            ctx.home.display().to_string()
        } else if let Some(rest) = home.strip_prefix("~/") {
            ctx.home.join(rest).display().to_string()
        } else {
            home.to_string()
        };
        account_env.insert(
            if agent == "claude-code" {
                "CLAUDE_CONFIG_DIR"
            } else {
                "CODEX_HOME"
            }
            .into(),
            home,
        );
    }
    if agent == "opencode" {
        let mut inline: Value = serde_json::from_str(
            ctx.env
                .get("OPENCODE_CONFIG_CONTENT")
                .map(String::as_str)
                .unwrap_or("{}"),
        )
        .map_err(|_| invalid("Invalid OPENCODE_CONFIG_CONTENT"))?;
        if !inline.is_object() {
            return Err(invalid("Invalid OPENCODE_CONFIG_CONTENT"));
        }
        inline["default_agent"] = json!("build");
        if let Some(model) = runner["model"].as_str() {
            inline["model"] = json!(model);
        }
        account_env.insert("OPENCODE_CONFIG_CONTENT".into(), inline.to_string());
    }
    let service = ctx
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let login = LoginEnv::new().terminal_env(&service, &ctx.home);
    let keep_color = match &login {
        TerminalEnv::Login { profile_keys, .. } => profile_keys.clone(),
        _ => vec![],
    };
    let built = executor_env(&login, &service, &account_env, "", workspace);
    let mut env = built.env;
    env.retain(|key, _| !key.starts_with("PACER_"));
    env.insert("HOME".into(), ctx.home.display().to_string());
    if connection && need == Need::Launch {
        env.extend(endpoint_env(
            ctx,
            text(runner, "account"),
            &strategy["accounts"],
        )?);
    }
    let binary =
        pacer_exec::login_env::on_path(env.get("PATH").map(String::as_str).unwrap_or(""), bin)
            .ok_or_else(|| refused(format!("{bin} is not available on PATH")))?
            .display()
            .to_string();
    let account_key = format!("{:x}", Sha256::digest(json!([agent, account]).to_string()));
    Ok(Executor {
        agent: agent.into(),
        binary,
        model: runner["model"].as_str().map(str::to_string),
        env,
        umask: built.umask,
        keep_color,
        account_key,
    })
}

/// Another model than the runner's: OpenCode's terminal takes it from its configuration.
pub(crate) fn use_model(e: &mut Executor, model: Option<String>) -> Result<(), CoreError> {
    if e.agent == "opencode"
        && let Some(raw) = e.env.get("OPENCODE_CONFIG_CONTENT")
    {
        let mut inline: Value = serde_json::from_str(raw).map_err(internal)?;
        match (&model, inline.as_object_mut()) {
            (Some(model), _) => inline["model"] = json!(model),
            (None, Some(map)) => {
                map.remove("model");
            }
            (None, None) => {}
        }
        e.env
            .insert("OPENCODE_CONFIG_CONTENT".into(), inline.to_string());
    }
    e.model = model;
    Ok(())
}

pub(crate) async fn prepare(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let input = text(params, "repo");
    let path = if Path::new(input).is_absolute() {
        input.to_string()
    } else {
        pacer_repos::list_repos(ctx, true)
            .map_err(internal)?
            .into_iter()
            .find(|r| r.key == input)
            .map(|r| r.path)
            .ok_or_else(|| invalid("Choose a repository"))?
    };
    let repo = pacer_repos::resolve_repo_read_only(ctx, &path, true)?;
    let path = Path::new(text(&repo, "path"));
    let branches = git(
        ctx,
        path,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .await?;
    let base = match git(
        ctx,
        path,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .await
    {
        Ok(base) => base,
        Err(_) => git(ctx, path, &["symbolic-ref", "--short", "HEAD"])
            .await
            .unwrap_or_else(|_| "HEAD".into()),
    };
    let trees = git(ctx, path, &["worktree", "list", "--porcelain", "-z"]).await?;
    let mut checkouts = Vec::new();
    for field in trees.split('\0') {
        if let Some(path) = field.strip_prefix("worktree ") {
            checkouts.push(json!({"path":path,"branch":"Detached HEAD","dirty":false}));
        } else if let Some(branch) = field.strip_prefix("branch ")
            && let Some(last) = checkouts.last_mut()
        {
            last["branch"] = json!(branch.trim_start_matches("refs/heads/"));
        }
    }
    for checkout in &mut checkouts {
        checkout["dirty"] = json!(
            git(
                ctx,
                Path::new(text(checkout, "path")),
                &["status", "--porcelain"]
            )
            .await
            .map_or(true, |s| !s.trim().is_empty())
        );
    }
    let strategy = load_strategy(&ctx.pacer_home).map_err(internal)?;
    let projects = pacer_lifecycle::read_project_strategies(&ctx.pacer_home).map_err(internal)?;
    let mut executors = Vec::new();
    for id in strategy["providers"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if params["executor"]
            .as_str()
            .is_some_and(|selected| selected != id)
        {
            continue;
        }
        let input = json!({"brief":{"goal":"Interactive conversation","repo":path},"kind":null,"executor":id,"dispatch":{"allowDelegation":true}});
        // Applied after the CLI probe, as `prepareSession` does: a CLI that cannot be used says so
        // first, and the plugin gate sees every usable CLI, an excluded one included.
        let excluded = pacer_lifecycle::validate_current(
            &strategy,
            &input,
            &projects,
            Some(&repo),
            &json!({}),
        )
        .err()
        .map(|e| refused(e.to_string()).message);
        let selected = executor(ctx, id, path, Need::Probe);
        let (agent, version, reason) = match selected {
            Ok(e) => {
                let version = command(&[e.binary.clone(), "--version".into()], path, &e.env).await;
                let help = command(&[e.binary, "--help".into()], path, &e.env).await;
                let reason = match help {
                    Ok(ref help) => required(&e.agent)
                        .iter()
                        .find(|option| !conversation_launch::has_option(help, option))
                        .map(|option| {
                            format!("{} is missing interactive CLI option {option}", e.agent)
                        }),
                    Err(_) => Some("Agent CLI help is unavailable".into()),
                };
                (
                    e.agent,
                    version
                        .unwrap_or_else(|_| "unknown".into())
                        .trim()
                        .to_string(),
                    reason,
                )
            }
            Err(error) => (String::new(), "unknown".into(), Some(error.message)),
        };
        // A usable CLI asks `agentSession.capabilities`, which fails while its plugin is off, so `session.prepare` fails.
        // Its capabilities are the CLI's own: an executor routing excludes is unavailable but keeps them.
        let usable = reason.is_none();
        if usable {
            pacer_plugin_ops::bundled::call_gate(ctx, "pacer-agent-session")?;
        }
        let reason = reason.or(excluded);
        let available = reason.is_none();
        let mut entry = json!({"id":id,"agent":agent,"account":pacer_lifecycle::resolve_runner(&strategy,id).map(|r| &r["account"]),"version":version,"available":available,
            "capabilities":{"interactive":usable,"resume":usable,"launchImages":usable && agent=="codex","liveImages":false,"files":usable}});
        if let Some(reason) = reason {
            entry["reason"] = json!(reason);
        }
        executors.push(entry);
    }
    Ok(
        json!({"repo":repo,"branches":branches.lines().collect::<Vec<_>>(),"base":base.trim(),"checkouts":checkouts,"executors":executors}),
    )
}

fn required(agent: &str) -> &[&str] {
    match agent {
        "claude-code" => &[
            "--session-id",
            "--resume",
            "--add-dir",
            "--model",
            "--settings",
        ],
        "codex" => &[
            "--config",
            "--cd",
            "--sandbox",
            "--add-dir",
            "--model",
            "--image",
            "--dangerously-bypass-hook-trust",
        ],
        _ => &["--standalone", "--session", "--prompt"],
    }
}

/// Local late guard from `src/executors/availability.ts`; never refresh providers.
pub(crate) fn exclusions(ctx: &Ctx, strategy: &Value) -> Value {
    use pacer_status::{evidence as e, marks};
    let blocked = marks::read_blocked(ctx);
    let limits = marks::active_limit_observations(ctx);
    let mut result = json!({});
    for (id, runner) in strategy["runners"].as_object().into_iter().flatten() {
        let matches = |key: &str| {
            key == id
                || runner["account"] == key
                || pacer_lifecycle::resolve_runner(strategy, key).is_some_and(|r| r["id"] == *id)
        };
        if blocked.keys().any(|key| matches(key)) {
            result[id] = json!("Blocked by you");
            continue;
        }
        let account = &strategy["accounts"][text(runner, "account")];
        let scope = e::account_scope(account, &strategy["hosts"]);
        let saved = e::read_evidence(ctx, &scope);
        let mut incoming = e::empty_evidence();
        let mut budget = Vec::new();
        for limit in limits.iter().filter(|l| matches(&l.key)) {
            let o = &limit.observation;
            let manual = o["manual"] == true;
            if !manual
                && (o["scope"]["identity"] != scope["identity"]
                    || saved["retiredAt"]
                        .as_f64()
                        .is_some_and(|at| o["observedAt"].as_f64().is_none_or(|t| t <= at)))
            {
                continue;
            }
            budget.push(e::evidence_fact(o.get("scope").filter(|scope| !scope.is_null()).unwrap_or(&scope),
                if manual {"configuration"} else {"execution"}, o["observedAt"].as_f64(), o["until"].as_f64(),
                "quota_failure", json!({"name":"limit","usedPct":100,"resetsAt":o["until"],"lengthS":pacer_status::freshness::LIMIT_WINDOW_LENGTH_S,"paced":false}), None));
        }
        incoming["budget"] = json!(budget);
        let policy = json!([account["weeklyUsd"], account["weeklyTokens"]]).to_string();
        let mut evidence = e::reconcile_evidence(
            &saved["evidence"]["facts"],
            &incoming,
            ctx.now,
            Some(&policy),
        );
        if let Some(facts) = evidence["facts"]["budget"].as_array_mut() {
            facts.retain(|f| f["source"] != "metered" || f["budgetPolicy"] == policy);
        }
        let mut eligibility_scope = scope.clone();
        eligibility_scope["runner"] = json!(id);
        eligibility_scope["model"] = runner
            .get("model")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!("default"));
        eligibility_scope["host"] = runner
            .get("host")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!("local"));
        let decision = pacer_engine::evaluate_eligibility(
            &json!({"now":ctx.now,"scope":eligibility_scope,"usage":account["usage"],"allowPaid":account["allowPaid"],"evidence":evidence,"restrictions":[]}),
        );
        if decision["reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["code"] == "budget_exhausted")
        {
            result[id] = json!("exhausted");
        }
    }
    result
}
