//! `assistant.status`: whether the assistant can answer now, and if not why (`assistantStatus` and `admit` in
//! `service.ts`). Admission reads the usage the service already cached; it never starts a usage read.
use super::backends;
use super::strategy::{self, Place, agent_name, endpoint_for, put};
use super::{NOT_SET_UP, local_midnight, local_zone, with_db};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{CoreError, OpFuture},
};
use pacer_status::{
    activity::ActivityRebuilds,
    compute::{StatusOptions, StatusRuntime, compute_status},
    login_path::LoginPaths,
    readers::BuiltinDoor,
    usage::NativeUsage,
};
use pacer_store::assistant::{self, Settings};
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};

/// The service's cached status, computed without a live usage read.
pub trait CachedStatus: Send + Sync {
    fn status<'a>(&'a self, ctx: &'a Ctx) -> OpFuture<'a>;
}

/// `computeStatus(..., { cacheOnly: true })` over the built-in readers: the usage the service already cached.
struct Cached(Arc<StatusRuntime>);

impl CachedStatus for Cached {
    fn status<'a>(&'a self, ctx: &'a Ctx) -> OpFuture<'a> {
        Box::pin(async move {
            let strategy = load_strategy(&ctx.pacer_home)?;
            let options = StatusOptions {
                read_only: true,
                cache_only: true,
                ..StatusOptions::default()
            };
            compute_status(ctx, &strategy, &options, &self.0).await
        })
    }
}

fn cached() -> &'static Cached {
    static SOURCE: OnceLock<Cached> = OnceLock::new();
    SOURCE.get_or_init(|| {
        let door = BuiltinDoor::new();
        Cached(Arc::new(StatusRuntime {
            usage: NativeUsage::new(door.clone()),
            door,
            login: LoginPaths::new(),
            activity: ActivityRebuilds::new(),
        }))
    })
}

/// The service's cached status (`computeStatus(..., { cacheOnly: true })`): never a live usage read.
pub async fn cached_status(ctx: &Ctx) -> Result<Value, CoreError> {
    cached().status(ctx).await
}

/// `budgetView`: the cached usage, pace and resets per account the `budget` tool reads. Never triggers a live usage
/// read or a limits refresh.
pub async fn budget_view(ctx: &Ctx) -> Result<Value, CoreError> {
    let status = cached_status(ctx).await?;
    let accounts: Vec<Value> = status["accounts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|a| {
            let mut row = Map::new();
            for key in [
                "name",
                "kind",
                "verdict",
                "usedPct",
                "pacePct",
                "resetsAt",
                "window",
                "stale",
                "capturedAt",
            ] {
                put(&mut row, key, a.get(key));
            }
            Value::Object(row)
        })
        .collect();
    let mut out = Map::new();
    put(&mut out, "mode", status.get("mode"));
    put(&mut out, "planner", status.get("planner"));
    out.insert(
        "paused".into(),
        status.get("paused").cloned().unwrap_or(Value::Null),
    );
    out.insert("accounts".into(), Value::Array(accounts));
    Ok(Value::Object(out))
}

pub(super) struct Refusal {
    pub reason: String,
    pub hint: Option<&'static str>,
}

fn refuse(reason: impl Into<String>, hint: Option<&'static str>) -> Refusal {
    Refusal {
        reason: reason.into(),
        hint,
    }
}

fn place(settings: &Settings) -> Place {
    Place {
        account: settings.account.clone(),
        backend: settings.backend.clone(),
        runner: settings.runner.clone(),
        model: settings.model.clone(),
    }
}

/// What `service.ts` says while no plugin answers a backend's turns.
pub(super) const NO_EXECUTOR_PLUGIN: &str = "No plugin answers the assistant's executor backend.";

/// Pacing for one turn. A refused turn is never moved to another account.
async fn admit(
    ctx: &Ctx,
    settings: &Settings,
    turns_today: f64,
    source: &dyn CachedStatus,
) -> Result<Option<Refusal>, CoreError> {
    let Some(account) = settings.account.as_deref().filter(|a| !a.is_empty()) else {
        return Ok(Some(refuse(NOT_SET_UP.0, Some(NOT_SET_UP.1))));
    };
    // Each backend needs a plugin that answers whole turns with `assistant.reply`.
    if settings.backend == "executor"
        && !pacer_plugin_ops::bundled::is_on(ctx, "assistant-executor")
    {
        return Ok(Some(refuse(
            NO_EXECUTOR_PLUGIN,
            Some("Choose pacer's agent in Settings › Assistant."),
        )));
    }
    let strategy = strategy::load(ctx)?;
    let Some(endpoint) = endpoint_for(ctx, &strategy, &place(settings)) else {
        return Ok(Some(refuse(
            "The account chosen for the assistant is no longer available.",
            Some("Choose another account in Settings › Assistant."),
        )));
    };
    if settings.backend == "pacer" && pacer_plugin_ops::bundled::is_disabled(ctx, "assistant-pacer")
    {
        return Ok(Some(refuse(
            super::backends::PACER_UNAVAILABLE,
            Some("Update or repair pacer to install its assistant binary."),
        )));
    }
    // Ask mode runs only on an account that passed the fail-closed check with today's CLI.
    if settings.backend == "executor" {
        let adapter = backends::ask_adapter_for(ctx, &strategy["accounts"][&endpoint.name]);
        if let Some(adapter) = adapter {
            let name = endpoint.name.clone();
            let check = backends::blocking(ctx, move |ctx| {
                backends::selftest_status(ctx, &name, adapter)
            })
            .await;
            if !check.ok {
                return Ok(Some(refuse(
                    check.reason.unwrap_or_default(),
                    Some("Run the ask-mode check in Settings › Assistant."),
                )));
            }
        }
    }
    let limit = settings.limit("turnsPerDay");
    if turns_today >= limit as f64 {
        return Ok(Some(refuse(
            format!("The assistant reached its limit of {limit} turns today."),
            Some("The limit resets at midnight, or raise it in Settings."),
        )));
    }
    let status = source.status(ctx).await?;
    let row = status["accounts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["name"].as_str() == Some(account)));
    let reserve = strategy
        .pointer("/dispatch/reservePct")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if let Some(row) = row {
        let exhausted = row["verdict"] == "EXHAUSTED";
        let within = reserve > 0.0
            && row["usedPct"]
                .as_f64()
                .is_some_and(|used| 100.0 - used <= reserve);
        if exhausted || within {
            let reason = if exhausted {
                format!("{account} has no capacity left.")
            } else {
                format!("{account} is within its {}% reserve.", js_number(reserve))
            };
            return Ok(Some(refuse(
                reason,
                Some(
                    "The assistant stays on the account you chose. It never moves to another one.",
                ),
            )));
        }
    }
    let mode = status["mode"].as_str().unwrap_or("");
    if strategy.pointer("/planner/account").and_then(Value::as_str) == Some(account)
        && matches!(mode, "strict" | "emergency")
    {
        let planner = agent_name(
            strategy
                .pointer("/planner/agent")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let label = if mode == "strict" {
            "Strict"
        } else {
            "Emergency"
        };
        return Ok(Some(refuse(
            format!(
                "{planner} is in {label} mode. The assistant is paused to save the planner's budget."
            ),
            None,
        )));
    }
    Ok(None)
}

/// A number as a JavaScript template literal prints it.
fn js_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

/// Where the settings page shows the backend's CLI and capabilities: the chosen candidate row, else (for an
/// executor account whose row was filtered out) the CLI the account is driven through.
fn chosen(ctx: &Ctx, settings: &Settings, account: &str) -> (bool, Option<String>, Option<Value>) {
    let Ok(strategy) = strategy::load(ctx) else {
        return (false, None, None);
    };
    let rows = backends::candidates(ctx, &strategy);
    if let Some(row) = rows
        .iter()
        .find(|r| r["account"] == account && r["backend"] == settings.backend.as_str())
    {
        let cli = row["cli"].as_str().map(str::to_owned);
        return (
            row["liveTools"].as_bool().unwrap_or(false),
            cli,
            Some(row["capabilities"].clone()),
        );
    }
    if settings.backend == "executor"
        && let Some((adapter, capabilities)) = backends::account_cli(ctx, &strategy, account)
    {
        return (false, Some(adapter.id().to_owned()), Some(capabilities));
    }
    (false, None, None)
}

/// Admission for a turn now, over the service's cached status: none admits it.
pub(super) async fn admission(ctx: &Ctx) -> Result<Option<Refusal>, CoreError> {
    let (settings, today) = read(ctx)?;
    admit(ctx, &settings, today[0].as_f64().unwrap_or(0.0), cached()).await
}

/// `assistantStatus`.
pub(super) async fn status(ctx: &Ctx) -> Result<Value, CoreError> {
    status_with(ctx, cached()).await
}

/// `assistantStatus` over a given cached status.
pub(super) async fn status_with(ctx: &Ctx, source: &dyn CachedStatus) -> Result<Value, CoreError> {
    let (settings, today) = read(ctx)?;
    let account = settings.account.clone().filter(|a| !a.is_empty());
    let turns = today[0].as_f64().unwrap_or(0.0);
    let refusal = match &account {
        None => Some(refuse(NOT_SET_UP.0, Some(NOT_SET_UP.1))),
        Some(_) => match admit(ctx, &settings, turns, source).await {
            Ok(refusal) => refusal,
            Err(error) => Some(refuse(error.message, None)),
        },
    };
    let (live_tools, cli, capabilities) = match &account {
        Some(account) => {
            let (settings, account) = (settings.clone(), account.clone());
            backends::blocking(ctx, move |ctx| chosen(ctx, &settings, &account)).await
        }
        None => (false, None, None),
    };
    let mut out = Map::new();
    out.insert(
        "available".into(),
        json!(account.is_some() && refusal.is_none()),
    );
    out.insert("configured".into(), json!(account.is_some()));
    put(
        &mut out,
        "account",
        settings.account.as_ref().map(|a| json!(a)).as_ref(),
    );
    put(
        &mut out,
        "runner",
        settings.runner.as_ref().map(|r| json!(r)).as_ref(),
    );
    if account.is_some() {
        out.insert("backend".into(), json!(settings.backend));
    }
    put(
        &mut out,
        "model",
        settings
            .model
            .as_ref()
            .filter(|m| !m.is_empty())
            .map(|m| json!(m))
            .as_ref(),
    );
    out.insert("liveTools".into(), json!(live_tools));
    if let Some(cli) = cli {
        out.insert("cli".into(), json!(cli));
    }
    if let Some(capabilities) = capabilities {
        out.insert("capabilities".into(), capabilities);
    }
    if let Some(refusal) = refusal {
        out.insert("reason".into(), json!(refusal.reason));
        if let Some(hint) = refusal.hint {
            out.insert("hint".into(), json!(hint));
        }
    }
    out.insert("limits".into(), settings.limits_json());
    out.insert("retention".into(), settings.retention_json());
    out.insert("rev".into(), json!(settings.rev));
    let [turns, input, output] = today;
    out.insert(
        "today".into(),
        json!({"turns":turns,"input":input,"output":output}),
    );
    Ok(Value::Object(out))
}

/// The settings, and the day's use since local midnight.
fn read(ctx: &Ctx) -> Result<(Settings, [Value; 3]), CoreError> {
    let midnight = local_zone(ctx)
        .and_then(|zone| local_midnight(ctx.now, zone))
        .unwrap_or_else(|| (ctx.now / 86400.0).floor() * 86400.0);
    with_db(ctx, |db| {
        let settings = assistant::read_settings(db)?;
        Ok((settings, assistant::usage_since(db, midnight)?))
    })
    .and_then(|(settings, today)| {
        settings
            .map(|s| (s, today))
            .ok_or_else(super::unusable_settings)
    })
}
