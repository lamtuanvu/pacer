//! Core-off `account.usage.check` and `limits.refresh` for accounts that read a usage source
//! (S1.J). `account.usage.check` is a job on the generic engine; `limits.refresh` answers after
//! the reads, as `src/api/ops.ts` does. Both read through the service's status runtime, so the
//! broker's memo and last-good merge stay in one place.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_jobs::{JobFuture, JobHandler, JobRun};
use pacer_status::{
    compute::StatusRuntime,
    usage::{ReadMode, UsageReads},
};
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

static STATUS: Mutex<Option<Arc<StatusRuntime>>> = Mutex::new(None);

/// The door's status runtime, built once per serving process; usage jobs read through it.
pub(crate) fn set_status(rt: &Arc<StatusRuntime>) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(rt));
}

/// Whether a service set its status runtime in this process. A short-lived CLI process that runs
/// an operation in process has none, and must not leave work scheduled for after it exits.
pub(crate) fn serving() -> bool {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// The serving runtime; a process with no service (the CLI's in-process registry) reads through
/// a local one, as the TypeScript command did.
pub(crate) fn status() -> Result<Arc<StatusRuntime>, CoreError> {
    let serving = STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(serving.unwrap_or_else(super::local_lists::shared_runtime))
}

const STEP: &str = "Check usage";
const NEW_OBSERVATION: &str = "New usage observation received.";
const UNCHANGED: &str = "No new usage observation. The previous reading is unchanged.";

/// `checkAccountUsage`'s job body (`src/core/account-usage-check.ts`).
pub(crate) struct UsageCheckJob(pub Arc<StatusRuntime>);

impl JobHandler for UsageCheckJob {
    fn kind(&self) -> &'static str {
        "account.usage.check"
    }
    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        vec![STEP.into()]
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            let probe = run.params["probe"] == true;
            run.steps.start(
                STEP,
                Some(if probe {
                    "Running a small task to collect new telemetry"
                } else {
                    "Reading provider usage"
                }),
            );
            let redact = super::doctor_fix::redactor(&run.ctx);
            let failed = |message: String| {
                // Reader errors can carry a key or a token; the record and the reply never do.
                let message = redact(&message);
                run.steps.fail(STEP, &message);
                CoreError::new(Code::NotAllowed, message)
            };
            if probe {
                return match probe_check(&self.0, &run.ctx, &run.target).await {
                    Ok(()) => {
                        run.steps.pass(STEP, Some(NEW_OBSERVATION));
                        Ok(())
                    }
                    Err(message) => Err(failed(message)),
                };
            }
            let result = self
                .0
                .usage
                .refresh_account_usage(&run.ctx, &run.target, false)
                .await
                .map_err(|e| failed(e.message))?;
            let error = result["error"].as_str().filter(|e| !e.is_empty());
            match (result["outcome"].as_str(), error) {
                (Some("failed"), _) | (_, Some(_)) => Err(failed(error.map_or_else(
                    || "Usage check failed. Check provider sign-in and try again.".into(),
                    str::to_owned,
                ))),
                (Some("unsupported"), _) => Err(failed(
                    "Only limit hits are observable for this account. A current quota balance is unavailable."
                        .into(),
                )),
                (Some("updated"), _) => {
                    run.steps.pass(STEP, Some(NEW_OBSERVATION));
                    Ok(())
                }
                _ => {
                    run.steps.skip(STEP, Some(UNCHANGED));
                    Ok(())
                }
            }
        })
    }
}

const PROBE_PROMPT: &str = "Reply with OK only.";
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
/// `maxStdoutBytes: 2 MiB` of the probe; the shared bounded runner keeps 1 MiB (m3-a2 divergence).
const PROBE_OUTPUT_CAP: usize = 1 << 20;
const PROBE_FAILED: &str = "Claude Code usage check failed. Check this account\u{2019}s sign-in and subscription, then try again.";

/// Removes the probe's scratch directory however it ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn on_path(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    ctx.env
        .get("PATH")?
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// `subscriptionProbeEnv`: only native subscription auth may select billing for the probe, so it
/// keeps the harness coordinates and runtime essentials, never provider credentials, profiles,
/// loaders or routing overrides.
fn probe_env(ctx: &Ctx, folder: &Path) -> Map<String, Value> {
    const KEYS: [&str; 18] = [
        "PATH",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TZ",
        "USER",
        "LOGNAME",
        "SHELL",
        "SystemRoot",
        "WINDIR",
        "PATHEXT",
        "PACER_HOME",
        "PACER_PORT",
        "PACER_BIN",
        "PACER_BACKEND",
    ];
    let service: pacer_exec::login_env::Env = KEYS
        .iter()
        .chain(["PACER_NO_UPDATE_CHECK", "PACER_ORCA_USER_DATA"].iter())
        .filter_map(|k| ctx.env.get(*k).map(|v| ((*k).to_owned(), v.clone())))
        .collect();
    let mut account = pacer_exec::login_env::Env::new();
    account.insert("HOME".into(), ctx.home.display().to_string());
    // Claude's own default folder stays implicit through HOME: naming ~/.claude explicitly makes
    // Claude Code look up a different Keychain credential and report "Not logged in".
    if folder != ctx.home.join(".claude") {
        account.insert("CLAUDE_CONFIG_DIR".into(), folder.display().to_string());
    }
    let base = pacer_exec::login_env::TerminalEnv::Service {
        reason: "usage probe".into(),
    };
    let mut env = pacer_exec::env::executor_env(&base, &service, &account, "", Path::new("/")).env;
    // `executorEnv` without a task adds neither.
    env.remove("PACER_TASK_ID");
    env.remove("PWD");
    env.into_iter().map(|(k, v)| (k, json!(v))).collect()
}

/// `probeClaudeUsage` (`src/usage/claude-probe.ts`): one explicitly consented, bounded turn.
/// Claude owns authentication; pacer only captures the public telemetry of its stream.
async fn probe_claude(ctx: &Ctx, account: &Value) -> Result<(), String> {
    use pacer_account_ops::net::{Ran, run_with_stdin};
    let folder = if account["source"] == "default" {
        Some(pacer_status::folders::default_account_folder(ctx, "claude"))
    } else {
        pacer_account_ops::account_folder(ctx, account)
    };
    // No fallback to another native login.
    let folder = folder
        .filter(|f| f.is_dir())
        .ok_or("Account folder unavailable. Reconnect this account and try again.".to_owned())?;
    let binary = on_path(ctx, "claude")
        .ok_or("Claude Code is not installed. Install it and sign in to this account.")?;
    let root = ctx.pacer_home.join("scratch");
    let scratch = {
        use std::os::unix::fs::DirBuilderExt;
        let made = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root);
        let dir = root.join(format!("usage-{:08x}", rand::random::<u32>()));
        made.and_then(|()| std::fs::DirBuilder::new().mode(0o700).create(&dir))
            .map(|()| Scratch(dir))
            .map_err(|e| format!("could not create the probe directory: {e}"))?
    };
    let argv: Vec<String> = [
        &binary.display().to_string(),
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--max-turns",
        "1",
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--setting-sources",
        "",
        "--no-session-persistence",
        PROBE_PROMPT,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let ran = run_with_stdin(
        &argv,
        &probe_env(ctx, &folder),
        &scratch.0,
        PROBE_TIMEOUT,
        None,
    )
    .await;
    let stdout = match ran {
        Ran::Exited {
            code: 0, stdout, ..
        } if stdout.len() < PROBE_OUTPUT_CAP => stdout,
        _ => return Err(PROBE_FAILED.into()),
    };
    let at = Ctx {
        now: ctx.now.max(pacer_foundation::ctx::unix_now()),
        ..ctx.clone()
    };
    if pacer_runner_check::task::capture_claude_stream_usage(&at, account, &stdout) {
        Ok(())
    } else {
        Err("No new usage observation from Claude Code. The previous reading is unchanged. Update Claude Code and check this account\u{2019}s subscription.".into())
    }
}

/// The probe branch of `checkAccountUsage`: read, probe, read again fresh, and require a newer
/// reading with a used percentage.
async fn probe_check(rt: &StatusRuntime, ctx: &Ctx, name: &str) -> Result<(), String> {
    let strategy =
        pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(|e| e.to_string())?;
    let mut account = strategy["accounts"][name].clone();
    if account["name"].is_null() {
        account["name"] = json!(name);
    }
    let runners: Vec<Value> = strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|r| r.values().filter(|r| r["account"] == name).cloned())
        .collect();
    let hosts = strategy["hosts"].clone();
    let read = |ctx: Ctx, refresh: bool| {
        let (account, runners, hosts) = (account.clone(), runners.clone(), hosts.clone());
        async move {
            rt.usage
                .read_account_usage(
                    &ctx,
                    &account,
                    &runners,
                    &hosts,
                    ReadMode {
                        refresh,
                        ..ReadMode::default()
                    },
                )
                .await
                .map_err(|e| e.message)
        }
    };
    let prior = read(ctx.clone(), false).await?;
    probe_claude(ctx, &account).await?;
    let current = read(
        Ctx {
            now: ctx.now.max(pacer_foundation::ctx::unix_now()),
            ..ctx.clone()
        },
        true,
    )
    .await?;
    if let Some(error) = current["error"].as_str().filter(|e| !e.is_empty()) {
        return Err(error.to_owned());
    }
    let has_pct = current["windows"]
        .as_array()
        .is_some_and(|w| w.iter().any(|w| w["usedPct"].is_number()));
    let captured = current["capturedAt"].as_f64();
    let newer =
        captured.is_some_and(|c| c > prior["capturedAt"].as_f64().unwrap_or(f64::NEG_INFINITY));
    if current["stale"] == true || !has_pct || !newer {
        return Err("No new usage observation from Claude Code. The previous reading is unchanged. Update Claude Code, check this account\u{2019}s subscription and try again.".into());
    }
    Ok(())
}

pub(crate) fn account_usage_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let plan = pacer_account_ops::usage_check_plan(ctx, &params)?;
        let engine = pacer_jobs::engine(ctx);
        engine.register(Arc::new(UsageCheckJob(status()?)));
        engine
            .start(
                ctx,
                "account.usage.check",
                &plan.account,
                json!({"probe": plan.probe}),
            )
            .await
    })
}

pub(crate) fn limits_refresh(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let targets = pacer_config_ops::limits_refresh_ops::limits_refresh_targets(ctx, &params)?;
        let rt = status()?;
        let mut rows = Vec::with_capacity(targets.len());
        for (name, capability) in targets {
            if capability == "unavailable" {
                rows.push(
                    json!({"account": name, "capability": capability, "outcome": "unsupported",
                    "capturedAt": null, "source": null, "error": null}),
                );
            } else {
                rows.push(rt.usage.refresh_account_usage(ctx, &name, false).await?);
            }
        }
        Ok(json!({"accounts": rows}))
    })
}

/// `dispatch.refresh`: the backoff and refusals as before; otherwise status is computed here and
/// the observations written (`refreshObservations`, `src/dispatch/refresh.ts`).
pub(crate) fn dispatch_refresh(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        use pacer_dispatch_ops::planning_ops::{
            RefreshStep, refresh_ctx, refresh_observations, refresh_step,
        };
        let (runner, force) = match refresh_step(ctx, &params) {
            RefreshStep::Done(reply) => return reply,
            RefreshStep::NeedsStatus { runner, force } => (runner, force),
        };
        let rt = status()?;
        let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
            .map_err(|e| CoreError::new(Code::Internal, format!("load strategy: {e}")))?;
        // One clock for the status and the observations, as `refreshObservations` has.
        let at = refresh_ctx(ctx);
        let current =
            pacer_status::compute::compute_status(&at, &strategy, &Default::default(), &rt).await?;
        // Observation plugins are asked here; the wait never holds a request thread.
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            refresh_observations(&ctx, &current, runner.as_deref(), force)
        })
        .await
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
    })
}
