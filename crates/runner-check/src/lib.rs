//! `runner.check` (`checkRunner`, `src/core/runner-check.ts`): a job on the generic engine with
//! five steps (CLI found, signed in, usage readable, model offered, test task). The outcome of
//! every check is kept in `state/runner-checks.json`. A runner on a host is not checked here
//! (the host runner is S2.10); OpenCode runners take the endpoint test task of
//! `pacer-account-ops`, the other agents the scratch task in [`task`].
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

pub mod store;
pub mod task;
#[cfg(test)]
mod tests;

use pacer_config::strategy::load_strategy;
use pacer_endpoints::{Secret, redact_endpoint_error};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_jobs::{JobFuture, JobHandler, JobRun, StepApi};
use pacer_lifecycle::{resolve_runner, runner_check::usage_detail};
use pacer_models::{AvailableModels, Listing, ModelSource, closest_models, is_offered};
use pacer_status::{
    compute::StatusRuntime,
    cursor_cli,
    usage::{ReadMode, UsageReads},
};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

/// The five steps, in order.
pub const STEPS: [&str; 5] = [
    "CLI found",
    "Signed in",
    "Usage readable",
    "Model offered",
    "Test task",
];
const TEST_DETAIL: &str = "Write and run a one-line test in a scratch worktree";
const NO_USAGE_AFTER_TEST: &str = "Claude Code did not report current account usage after the test task. Update Claude Code and check that this account has a Pro or Max subscription.";

/// The job kind of `runner.check`; the service registers it with its status runtime.
/// With `pacer-planners` off the CLI is found by what [`PlannerDetect`] answers.
pub struct RunnerCheckJob(pub Arc<StatusRuntime>, pub PlannerDetect);

/// `agent.detect` with the compiled-in planners off: an installed planner plugin's rows, or
/// `plugin_unavailable` with none. The service supplies it; this crate cannot reach the plugin host.
pub type PlannerDetect = fn(Ctx) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send>>;

fn unknown(id: &str) -> CoreError {
    CoreError::new(Code::UnknownExecutor, format!("unknown runner {id}"))
}

impl JobHandler for RunnerCheckJob {
    fn kind(&self) -> &'static str {
        "runner.check"
    }

    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        STEPS.map(String::from).to_vec()
    }

    fn admit(&self, ctx: &Ctx, target: &str, _: &Value) -> Result<(), CoreError> {
        let strategy = load_strategy(&ctx.pacer_home)?;
        let runner = resolve_runner(&strategy, target).ok_or_else(|| unknown(target))?;
        if strategy["accounts"]
            .get(runner["account"].as_str().unwrap_or(""))
            .is_none()
        {
            return Err(unknown(target));
        }
        if !runner["host"].is_null() {
            return Err(CoreError::new(
                Code::Unavailable,
                "checking a runner on a host arrives with the host runner (S2.10)",
            )
            .hint("Check the runner from a Mac that runs it."));
        }
        Ok(())
    }

    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            let ctx = run.ctx.clone();
            let strategy = load_strategy(&ctx.pacer_home)?;
            let runner = resolve_runner(&strategy, &run.target)
                .cloned()
                .ok_or_else(|| unknown(&run.target))?;
            let account = strategy["accounts"][runner["account"].as_str().unwrap_or("")].clone();
            let mut current = STEPS[0].to_owned();
            let outcome = self
                .check(&ctx, &run.steps, &strategy, &runner, &account, &mut current)
                .await;
            let (passed, detail) = match outcome {
                Ok(()) => (true, "Executor is ready".to_owned()),
                Err(text) => {
                    let detail = redact(&ctx, &text);
                    run.steps.fail(&current, &detail);
                    (false, detail)
                }
            };
            // The result is kept whether the check passed or not; a store that cannot be
            // written never changes the verdict.
            let id = runner["id"].as_str().unwrap_or(&run.target);
            if let Err(error) = store::record(&ctx, id, passed, &detail) {
                eprintln!("pacer: runner-checks.json not written: {error}");
            }
            Ok(())
        })
    }
}

/// `redactEndpointError(message, <credential-named service variables>)`.
fn redact(ctx: &Ctx, text: &str) -> String {
    redact_endpoint_error(text, &secrets(ctx.env.iter(), false))
}

/// Variables named like a credential (and `PACER_KEY_*` of a child when asked): their values
/// never leave in a message.
fn secrets<'a>(vars: impl Iterator<Item = (&'a String, &'a String)>, keys: bool) -> Vec<Secret> {
    vars.filter(|(name, value)| {
        let lower = name.to_ascii_lowercase();
        !value.is_empty()
            && (["key", "token", "secret", "password"]
                .iter()
                .any(|w| lower.contains(w))
                || (keys && name.starts_with("PACER_KEY_")))
    })
    .map(|(_, value)| Secret::new(value))
    .collect()
}

fn agent_label(agent: &str) -> &'static str {
    match agent {
        "agy" => "Antigravity",
        "codex" => "Codex",
        "claude-code" => "Claude Code",
        "cursor" => "Cursor",
        "grok" => "Grok Build",
        "opencode" => "OpenCode",
        _ => "undefined",
    }
}

/// `ctx.which(name)`: the first executable file of that name on `PATH`.
fn on_path(ctx: &Ctx, name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    ctx.env
        .get("PATH")
        .map_or("", String::as_str)
        .split(':')
        .filter(|dir| !dir.is_empty())
        .any(|dir| {
            std::fs::metadata(std::path::Path::new(dir).join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn begin(steps: &StepApi<'_>, current: &mut String, name: &str, detail: &str) {
    *current = name.to_owned();
    steps.start(name, Some(detail));
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// The `limits.check` row of an account.
fn limits_row(limits: &Value, account: &str) -> Value {
    limits
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["account"] == account))
        .cloned()
        .unwrap_or(Value::Null)
}

impl RunnerCheckJob {
    async fn limits(&self, ctx: &Ctx, strategy: &Value, account: &str) -> Result<Value, String> {
        let parts = pacer_status::parts::broker_parts(ctx, json!({}), &self.0)
            .await
            .map_err(|e| e.message)?;
        Ok(limits_row(
            &pacer_engine::usage_broker::limits_check(ctx, strategy, &parts),
            account,
        ))
    }

    /// One pass over the five steps. `Err` is the failure text of the step `current` names.
    async fn check(
        &self,
        ctx: &Ctx,
        steps: &StepApi<'_>,
        strategy: &Value,
        runner: &Value,
        account: &Value,
        current: &mut String,
    ) -> Result<(), String> {
        let agent = runner["agent"].as_str().unwrap_or("");
        let name = account["name"].as_str().unwrap_or("");
        let usage = account["usage"].as_str().unwrap_or("");

        // 1. CLI found. The Cursor family resolves its CLI identity (shared with the status
        // sign-in reads), the others must be on PATH.
        let detail = format!("{} on this Mac", agent_label(agent));
        begin(steps, current, STEPS[0], &detail);
        let mut grok: Option<cursor_cli::Identity> = None;
        if cursor_cli::is_cursor_family(agent) {
            let mut env: HashMap<String, String> = ctx.env.clone();
            env.extend(task::account_env(ctx, account)?);
            let (c, name) = (ctx.clone(), agent.to_owned());
            let identity = tokio::task::spawn_blocking(move || {
                cursor_cli::resolve_build_cli(&c, None, &env, &name, true)
            })
            .await
            .map_err(|_| "the CLI identity check failed".to_owned())?;
            if identity.kind == Some("grok") {
                grok = Some(identity);
            } else if let Some(reason) = identity.reason {
                return Err(reason);
            }
        } else {
            let bins: &[&str] = match agent {
                "claude-code" => &["claude"],
                "codex" => &["codex"],
                "opencode" => &["opencode"],
                _ => &[],
            };
            // `detectAgents` asks the planner plugin; an unreadable strategy file is its error.
            let found = if pacer_planners::bundle_enabled(ctx).map_err(|e| e.message)? {
                bins.iter().any(|bin| on_path(ctx, bin))
            } else {
                let rows = (self.1)(ctx.clone()).await.map_err(|e| e.message)?;
                rows.as_array()
                    .is_some_and(|r| r.iter().any(|r| r["agent"] == agent && r["found"] == true))
            };
            if !found {
                return Err(pacer_planners::check::install_hint(agent)
                    .unwrap_or("Agent CLI not found")
                    .to_owned());
            }
        }
        steps.pass(STEPS[0], Some(&detail));

        // 2. Signed in: the shared local login state, never a usage reading.
        let detail = format!("Account {name}");
        begin(steps, current, STEPS[1], &detail);
        if let Some(identity) = &grok {
            if let Some(reason) = &identity.reason {
                return Err(reason.clone());
            }
        } else {
            let parts = pacer_status::parts::account_list_parts(ctx, &self.0)
                .await
                .map_err(|e| e.message)?;
            let status = parts["accounts"]
                .as_array()
                .and_then(|rows| rows.iter().find(|r| r["name"] == name));
            let Some(status) = status else {
                return Err(format!("Sign in to account {name}"));
            };
            if status["signedIn"] == false {
                let scope = pacer_status::evidence::account_scope(account, &strategy["hosts"]);
                let reason = pacer_status::signin::account_sign_in(ctx, account, &scope)["reason"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                return Err(format!("Sign in to account {name}{reason}"));
            }
        }
        steps.pass(STEPS[1], Some(&detail));

        // 3. Usage readable. Reactive and unmetered accounts have no usage reader to check.
        let has_usage = matches!(usage, "quota" | "metered");
        let mut row = self.limits(ctx, strategy, name).await?;
        let collect = account["kind"] == "claude"
            && usage == "quota"
            && (row["usedPct"].is_null() || truthy(&row["stale"]));
        // Native usage first appears after the agent runs with this account. Routing treats it
        // as unknown, so a missing first reading is skipped with its hint, not failed.
        let native = matches!(account["kind"].as_str(), Some("claude" | "codex"));
        if collect {
            steps.start(
                STEPS[2],
                Some("Collecting account usage from the test task"),
            );
        } else if native
            && !row.is_null()
            && row.get("capturedAt") == Some(&Value::Null)
            && row.get("usedPct") == Some(&Value::Null)
        {
            steps.start(STEPS[2], None);
            let detail = format!(
                "No usage reading yet{}{}",
                if truthy(&row["error"]) {
                    format!(" · {}", row["error"].as_str().unwrap_or(""))
                } else {
                    String::new()
                },
                if truthy(&row["hint"]) {
                    format!(" · {}", row["hint"].as_str().unwrap_or(""))
                } else {
                    String::new()
                }
            );
            steps.skip(STEPS[2], Some(&detail));
        } else {
            let detail = usage_detail(&row, usage);
            begin(steps, current, STEPS[2], &detail);
            if truthy(&row["error"]) {
                return Err(row["error"].as_str().unwrap_or("").to_owned());
            }
            if has_usage && row.is_null() {
                return Err("Usage reading unavailable".into());
            }
            steps.pass(STEPS[2], Some(&detail));
        }

        // 4. Model offered: the provider must still offer the runner's model; only a missing
        // listing (agent default or unknown) keeps the check from judging it.
        *current = STEPS[3].to_owned();
        let listing = listing(ctx, strategy, runner).await;
        steps.start(STEPS[3], None);
        let model = runner["model"].as_str().unwrap_or("");
        match &listing {
            Some(list) if list.source == ModelSource::None => {
                steps.skip(STEPS[3], Some("No model list for this agent"));
            }
            _ if model.is_empty() => steps.skip(STEPS[3], Some("Uses the agent's default model")),
            Some(AvailableModels {
                models: Some(models),
                ..
            }) if !models.is_empty() => {
                let list = listing.as_ref().ok_or("no listing")?;
                if is_offered(list, model) == Some(true) {
                    steps.pass(STEPS[3], Some(&format!("{model} is offered")));
                } else {
                    let closest = closest_models(list, model, 3);
                    let provider = account["provider"].as_str().unwrap_or(name);
                    return Err(format!(
                        "{model} is no longer offered by {provider}{}",
                        closest
                            .first()
                            .map_or(String::new(), |c| format!("; try {c}"))
                    ));
                }
            }
            other => {
                // An empty listing is unknown (sign-in dropped, provider renamed), never "no models".
                let note = other
                    .as_ref()
                    .and_then(|l| l.note.as_deref())
                    .unwrap_or("unknown");
                steps.skip(STEPS[3], Some(&format!("Could not check: {note}")));
            }
        }

        // 5. Test task.
        begin(steps, current, STEPS[4], TEST_DETAIL);
        self.test_task(ctx, runner, account).await?;
        steps.pass(STEPS[4], Some(TEST_DETAIL));
        if collect {
            // The initial reading was cached empty: read again, bypassing the cache, before
            // judging the telemetry the test task just emitted.
            begin(
                steps,
                current,
                STEPS[2],
                "Verifying account usage collected by the test task",
            );
            let runners: Vec<Value> = strategy["runners"]
                .as_object()
                .into_iter()
                .flat_map(|all| all.values())
                .filter(|r| r["account"] == name)
                .cloned()
                .collect();
            let mode = ReadMode {
                refresh: true,
                ..ReadMode::default()
            };
            let _ = self
                .0
                .usage
                .read_account_usage(ctx, account, &runners, &strategy["hosts"], mode)
                .await;
            row = self.limits(ctx, strategy, name).await?;
            let detail = usage_detail(&row, usage);
            begin(steps, current, STEPS[2], &detail);
            if row["usedPct"].is_null() || truthy(&row["stale"]) || truthy(&row["error"]) {
                return Err(NO_USAGE_AFTER_TEST.into());
            }
            steps.pass(STEPS[2], Some(&detail));
        }
        Ok(())
    }

    async fn test_task(&self, ctx: &Ctx, runner: &Value, account: &Value) -> Result<(), String> {
        if runner["agent"] == "opencode" {
            // The endpoint's own test task: its model, its key, its state file.
            let name = account["name"].as_str().unwrap_or("");
            let id = runner["id"].as_str();
            let state = pacer_account_ops::net::test_endpoint_for(ctx, name, id, task::TIMEOUT)
                .await
                .map_err(|e| e.message)?;
            return if state["state"] == "ready" {
                Ok(())
            } else {
                Err(state["detail"]
                    .as_str()
                    .unwrap_or("test task failed: unknown error")
                    .to_owned())
            };
        }
        task::run(ctx, runner, account, task::TIMEOUT)
            .await
            .map_err(|text| {
                let env =
                    task::executor_env(ctx, &task::account_env(ctx, account).unwrap_or_default());
                let all = secrets(env.iter().chain(ctx.env.iter()), true);
                let detail = redact_endpoint_error(&text, &all);
                format!(
                    "test task failed: {}",
                    if detail.is_empty() {
                        "unknown error"
                    } else {
                        &detail
                    }
                )
            })
    }
}

/// `availableModels(ctx, runner.id)` (no agent listings): `None` is a cache this build cannot
/// read.
async fn listing(ctx: &Ctx, strategy: &Value, runner: &Value) -> Option<AvailableModels> {
    let id = runner["id"].as_str().unwrap_or("");
    match pacer_models::available_models(&ctx.pacer_home, ctx.now, strategy, id) {
        Listing::Known(list) => Some(list),
        Listing::NeedsDiscovery(discovery) => {
            let process = pacer_account_ops::net::process_for(ctx);
            match pacer_models::discover(&ctx.pacer_home, discovery, &process).await {
                Listing::Known(list) => Some(list),
                _ => None,
            }
        }
        Listing::Unsupported => None,
    }
}
