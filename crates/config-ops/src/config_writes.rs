//! P2-C/P2-E operation effects. The transport retains the TS endpoint-plugin bridge;
//! final publication is performed only after that bridge has settled.
use pacer_config::{
    config_writes, executor_settings, notifications,
    settings::SettingsError,
    strategy::{StrategyError, list_strategy_reads, load_strategy, show_strategy},
    strategy_write,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    lock::{LockOptions, with_lock},
};
use pacer_models::Validation;
use serde_json::{Value, json};

pub(crate) const STRATEGY_HINT: &str =
    "Use strategy.list to choose a strategy and strategy.preview to validate a draft.";
#[allow(clippy::result_large_err)]
fn error(op: &str, error: StrategyError) -> CoreError {
    if matches!(error, StrategyError::Legacy(_)) {
        return error.into();
    }
    let message = error.to_string();
    let settings_conflict = op.starts_with("runner.settings.")
        && (message == "Executor settings changed elsewhere."
            || message == "Executor settings changed. Reload saved settings."
            || message.contains("changed during edit"));
    let code = if message == "Your settings changed while they were being updated. Try again."
        || settings_conflict
    {
        Code::Conflict
    } else if op == "runner.set" && message == "cannot edit the planner runner" {
        Code::NotAllowed
    } else {
        Code::InvalidInput
    };
    let mut error = CoreError::new(code, &message);
    // strategy.list maps through toCoreError without the strategyAction hint.
    if op.starts_with("strategy.") && op != "strategy.list" {
        error = error.hint(STRATEGY_HINT);
    } else if op == "runner.remove" {
        error = error.hint("Check the runner id, account and host configuration.");
    } else if message == "Executor settings changed elsewhere." {
        error = error.hint("Reload saved settings, then reapply your changes.");
    } else if matches!(op, "runner.set" | "runner.reorder" | "routing.set")
        && (message.starts_with("invalid strategy ")
            || message.starts_with("bad YAML:")
            || message.contains(" at line ")
            || message.starts_with("while parsing "))
    {
        error = error.hint("Check the strategy values and retry.");
    }
    error
}

pub(crate) fn settings_error(error: SettingsError) -> CoreError {
    let code = match error.code {
        "conflict" => Code::Conflict,
        "not_allowed" => Code::NotAllowed,
        "unavailable" => Code::Unavailable,
        _ => Code::InvalidInput,
    };
    let mut out = CoreError::new(code, error.message);
    if let Some(hint) = error.hint {
        out = out.hint(hint);
    }
    out
}

pub fn area(op: &str) -> Option<&'static str> {
    match op {
        "strategy.use" | "strategy.save" | "strategy.remove" => Some("strategy"),
        "account.add" | "account.edit" | "account.adopt" | "account.remove" | "account.set"
        | "account.test" => Some("accounts"),
        "runner.add"
        | "runner.set"
        | "runner.reorder"
        | "runner.remove"
        | "runner.settings.save"
        | "runner.models.set"
        | "runner.models.set_many" => Some("runners"),
        "host.add" | "host.set" | "host.remove" | "host.repo.map" | "host.account.add" => {
            Some("hosts")
        }
        "dispatch.tierTargets.set" => Some("strategy"),
        "routing.set" => Some("routing"),
        "notifications.set" => Some("config"),
        "delegation.pause" | "delegation.resume" => Some("delegation"),
        "mode.hold" | "mode.release" => Some("mode"),
        "machine.set" | "machine.rotate" => Some("machine"),
        "project.messaging.set" | "project.messaging.remove" => Some("project-messaging"),
        "project.strategy.set" | "project.strategy.remove" => Some("project-strategies"),
        "discovery.set" | "discovery.respond" | "discovery.network.set" => Some("discovery"),
        _ => None,
    }
}
pub fn syncs_endpoints(op: &str) -> bool {
    matches!(
        op,
        "account.add"
            | "account.edit"
            | "account.adopt"
            | "account.remove"
            | "host.add"
            | "host.set"
            | "host.remove"
            | "host.repo.map"
            | "host.account.add"
            | "runner.add"
            | "runner.set"
            | "runner.reorder"
            | "runner.remove"
            | "routing.set"
            | "runner.models.set"
            | "runner.models.set_many"
            | "dispatch.tierTargets.set"
    )
}

/// Whether `op` must reach the endpoint plugin bridge to complete. With the core switched off
/// nothing does: the Rust endpoint store renders `opencode.json` itself ([`sync_endpoints_native`]).
/// With a core expected and unreachable the write still fails as `unavailable`, so no write
/// leaves an endpoint out of sync unannounced.
pub fn endpoint_sync_required(op: &str) -> bool {
    syncs_endpoints(op) && !pacer_foundation::core_off::is_off()
}

/// The direct call that replaces the endpoint plugin sync when the core is off: re-render
/// `opencode/opencode.json` from the strategy just written. A home with no loadable strategy has no
/// endpoints to render. The message holds no path or key.
#[allow(clippy::result_large_err)]
pub fn sync_endpoints_native(ctx: &Ctx) -> Result<(), CoreError> {
    // No loadable strategy means no endpoints to render; a write that already committed (a host
    // edit with a broken strategy beside it) must not report failure for that.
    let Ok(strategy) = pacer_config::strategy::load_strategy(&ctx.pacer_home) else {
        return Ok(());
    };
    // `syncEndpointConfig`: the edit is saved; with no endpoint plugin to render the config the person
    // is told, and any other failure is the answer.
    let rendered = pacer_account_ops::net::endpoint_plugin(ctx).and_then(|plugin| match plugin {
        Some(plugin) => plugin.sync(ctx, &strategy["accounts"]),
        None => pacer_endpoints::sync_config(ctx).map(drop).map_err(|_| {
            CoreError::new(
                Code::Internal,
                "endpoint configuration could not be written",
            )
        }),
    });
    match rendered {
        Err(error) if error.code == Code::PluginUnavailable => {
            if strategy["accounts"]
                .as_object()
                .is_some_and(|a| a.values().any(|account| account["connection"].is_object()))
            {
                let _ = pacer_store::append_activity(
                    ctx,
                    serde_json::json!({"kind": "config", "level": "warn", "text": format!(
                        "Settings saved, but the OpenCode endpoint configuration was not updated: {}",
                        error.message
                    )}),
                );
            }
            Ok(())
        }
        other => other,
    }
}

/// A model check that needs model discovery from the core process, which arrives with the
/// executors slice (S2). Answered promptly, with `data.slice`, and nothing written.
pub fn models_unavailable(op: &str) -> CoreError {
    // With the core off nothing arrives later: the listing TypeScript would reply with (a cache
    // nested deeper than the native reader follows, a catalog entry its fact lookup throws on) is
    // a fixed refusal (SW2-3b).
    if pacer_foundation::core_off::is_off() {
        return CoreError::new(
            Code::Internal,
            format!("{op} could not list the models of this runner"),
        )
        .hint("Retry with refresh. If it fails again, a saved model list under the pacer home (cache/available-models, cache/models.json) holds data pacer cannot read.");
    }
    let mut data = serde_json::Map::new();
    data.insert("slice".into(), json!("S2"));
    CoreError::new(
        Code::Unavailable,
        format!("{op} needs model discovery for this runner, which arrives with the executors slice (S2)"),
    )
    .data(data)
}

#[allow(clippy::result_large_err)]
pub fn finish(ctx: &Ctx, op: &str, result: &Value) -> Result<(), CoreError> {
    if op == "strategy.use" {
        let name = result["name"].as_str().unwrap_or("");
        report(pacer_store::publish(
            ctx,
            &[
                json!({"type":"alert","data":{"key":"strategy-switch","level":"info","title":format!("Switched to strategy {name}"),"body":"Nothing to do.","notification":{"kind":"strategy","strategy":name},"at":ctx.now}}),
            ],
        ));
    }
    // The interactive `runner.add` opens a terminal (or names the command) and edits nothing.
    if op == "runner.add" && result.get("opened").is_some() {
        return Ok(());
    }
    match area(op) {
        Some(area) => publish(ctx, area),
        None => Ok(()),
    }
}
/// `config.set` publishes from its handler, before it releases the edit key.
#[allow(clippy::result_large_err)]
pub(crate) fn publish(ctx: &Ctx, area: &str) -> Result<(), CoreError> {
    match pacer_store::publish_config_change(ctx, area) {
        Ok(result) => {
            report(result);
            Ok(())
        }
        Err(error) => Err(CoreError::new(Code::InvalidInput, error.to_string())),
    }
}
fn report(report: pacer_store::PublishReport) {
    for error in report.errors {
        eprintln!("pacer: config publication failed: {error}");
    }
}

fn legacy_dir(ctx: &Ctx) -> std::path::PathBuf {
    legacy_dir_for_platform(ctx, cfg!(target_os = "macos"))
}

pub fn legacy_dir_for_platform(ctx: &Ctx, macos: bool) -> std::path::PathBuf {
    let base = ctx
        .env
        .get("PACER_ORCA_USER_DATA")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            if macos {
                ctx.home.join("Library/Application Support/orca")
            } else {
                ctx.env
                    .get("XDG_CONFIG_HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| ctx.home.join(".config"))
                    .join("orca")
            }
        });
    base.join("plugins-data/lamtuanvu.pacer")
}

/// `runnersConfig.set`: a string model is checked after the runner and rank
/// refusals and before the edit; its warning follows the routing warnings.
#[allow(clippy::result_large_err)]
async fn set_runner(ctx: &Ctx, id: &str, p: &Value) -> Result<Value, CoreError> {
    let home = &ctx.pacer_home;
    let mut unverified = None;
    if let Some(model) = p["model"].as_str() {
        let strategy = load_strategy(home)?;
        match crate::runner_ops::model_check(ctx, &strategy, id, model).await {
            Validation::NotReached => {}
            Validation::Accepted(warning) => unverified = warning,
            Validation::Refused { message, hint } => {
                let refused = CoreError::new(Code::InvalidInput, message);
                return Err(match hint {
                    Some(hint) => refused.hint(hint),
                    None => refused,
                });
            }
            Validation::NeedsCore => {
                return Err(models_unavailable("runner.set"));
            }
        }
    }
    let mut result = config_writes::set_runner(home, id, p).map_err(|e| error("runner.set", e))?;
    if let (Some(warning), Some(warnings)) = (unverified, result["warnings"].as_array_mut()) {
        warnings.push(Value::String(warning));
    }
    Ok(result)
}

fn run<'a>(ctx: &'a Ctx, op: &'static str, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        let p = super::config_params::parse(op, params)?;
        let name = p["name"].as_str().unwrap_or("");
        let id = p["id"].as_str().unwrap_or("");
        let home = &ctx.pacer_home;
        if matches!(op, "runner.set" | "runner.reorder" | "routing.set") {
            load_strategy(home)?;
        }
        let result = match op {
            "strategy.list" => list_strategy_reads(home),
            "strategy.show" => show_strategy(home, name),
            "strategy.use" => strategy_write::use_strategy(home, name),
            "strategy.save" => {
                let millis = (ctx.now * 1000.0).trunc() as i64;
                let date = chrono::DateTime::from_timestamp_millis(millis).ok_or_else(|| {
                    CoreError::new(Code::InvalidInput, "Invalid time value").hint(STRATEGY_HINT)
                })?;
                strategy_write::save_strategy(
                    home,
                    name,
                    &p["draft"],
                    p["reason"].as_str().unwrap_or(""),
                    strategy_write::SaveOptions {
                        who: ctx
                            .env
                            .get("PACER_AGENT")
                            .or_else(|| ctx.env.get("ORCA_AGENT"))
                            .map(String::as_str)
                            .unwrap_or("agent"),
                        now_iso: &date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                        overwrite: p["overwrite"] == true,
                        active_ok: false,
                    },
                )
                .map(|value| json!({"name":value["name"],"path":value["path"]}))
            }
            "strategy.remove" => {
                if name == "default"
                    || load_strategy(home).map_err(|e| error(op, e))?["name"] == name
                {
                    return Err(CoreError::new(
                        Code::NotAllowed,
                        format!(
                            "cannot delete the {} strategy",
                            if name == "default" {
                                "default"
                            } else {
                                "active"
                            }
                        ),
                    )
                    .hint("Switch to another strategy first; default cannot be removed."));
                }
                strategy_write::remove_strategy(home, name).map(|_| json!({"removed":true}))
            }
            "routing.get" => config_writes::get_routing(home),
            "routing.set" => {
                let rules = p["rules"].as_array().cloned().unwrap_or_default();
                // Keep the TS operation's actionable hints at the API boundary.
                let strategy = load_strategy(home)
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                if rules.is_empty()
                    || rules.last().is_some_and(|r| r.get("kinds").is_some())
                    || rules
                        .iter()
                        .take(rules.len().saturating_sub(1))
                        .any(|r| r.get("kinds").is_none())
                {
                    return Err(CoreError::new(
                        Code::InvalidInput,
                        "the default routing rule must be last",
                    )
                    .hint("End the rules with one rule without kinds."));
                }
                match config_writes::set_routing(home, &rules) {
                    Err(e) if e.to_string().starts_with("unknown executor ") => {
                        return Err(CoreError::new(Code::InvalidInput, e.to_string()).hint(
                            format!(
                                "available: {}",
                                strategy["runners"]
                                    .as_object()
                                    .map(|r| r.keys().cloned().collect::<Vec<_>>().join(", "))
                                    .unwrap_or_default()
                            ),
                        ));
                    }
                    result => result,
                }
            }
            "runner.set" => return set_runner(ctx, id, &p).await,
            "runner.reorder" => config_writes::reorder_runners(
                home,
                &p["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            ),
            "runner.remove" => config_writes::remove_runner(home, id).map(|value| {
                let mut result = json!({"removed":true,"id":value["id"],"diff":value["diff"]});
                if let Some(migrated) = value.get("migrated") {
                    result["migrated"] = migrated.clone();
                }
                result
            }),
            "runner.settings.get" => {
                return executor_settings::read_executor_settings(home).map_err(|e| error(op, e));
            }
            "runner.settings.save" => {
                // Matches TS withLock('executor-settings') + mutation(..., "runners", ...).
                // No endpoint-plugin sync: finishNativeConfigEdit does not cover this op.
                return with_lock(ctx, "executor-settings", LockOptions::default(), || {
                    executor_settings::save_executor_settings(home, &p)
                })
                .map_err(|e| CoreError::new(Code::Unavailable, e.to_string()))?
                .map_err(|e| error(op, e));
            }
            "notifications.get" => {
                return notifications::get_level(home, &legacy_dir(ctx))
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()));
            }
            "notifications.set" => {
                let level = p.get("level").and_then(Value::as_str);
                let sound = p.get("sound").and_then(Value::as_str);
                return notifications::set(home, level, sound).map_err(|e| {
                    let code = if matches!(
                        e,
                        notifications::NotificationError::InvalidLevel
                            | notifications::NotificationError::InvalidSound
                            | notifications::NotificationError::Empty
                    ) {
                        Code::InvalidInput
                    } else {
                        Code::Internal
                    };
                    CoreError::new(code, e.to_string())
                });
            }
            "config.set" => return super::config_set_ops::config_set(ctx, &p),
            _ => return Err(CoreError::new(Code::UnknownOp, op)),
        };
        result.map_err(|e| error(op, e))
    })
}
macro_rules! handler {
    ($($name:ident => $op:literal),* $(,)?) => {$(pub fn $name(ctx: &Ctx, params: Value) -> OpFuture<'_> { run(ctx,$op,params) })*};
}
handler! { strategy_list => "strategy.list", strategy_show => "strategy.show", strategy_use => "strategy.use", strategy_save => "strategy.save", strategy_remove => "strategy.remove", routing_get => "routing.get", routing_set => "routing.set", runner_set => "runner.set", runner_reorder => "runner.reorder", runner_remove => "runner.remove", runner_settings_get => "runner.settings.get", runner_settings_save => "runner.settings.save", notifications_get => "notifications.get", notifications_set => "notifications.set", config_set => "config.set" }
