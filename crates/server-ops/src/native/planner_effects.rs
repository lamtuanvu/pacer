//! Native Core effects of `strategy.build`: the rendered live status and the planner terminal.
//! Both used to be asked of the TypeScript core through `/_internal/setup-effects`; this answers
//! them in process so the op works with the core off. Every other effect kind (the endpoint
//! probes and the Ollama request of `setup.init`) still goes to the inner bridge.
use super::plugin_skills;
use pacer_config::strategy::load_strategy;
use pacer_config_ops::setup_effects::SetupEffects;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_planners::manage::{self, Selection};
use pacer_status::{
    compute::{StatusOptions, StatusRuntime, compute_status},
    render_text::render_text,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

pub struct PlannerEffects<'a> {
    pub inner: &'a mut dyn SetupEffects,
    pub ctx: Ctx,
    /// The door's status runtime; `None` leaves `status_text` to the inner bridge (the stdio
    /// door with a core, whose plugin frames only its input loop can pump).
    pub status: Option<Arc<StatusRuntime>>,
}

impl SetupEffects for PlannerEffects<'_> {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            match (request["kind"].as_str(), &self.status) {
                (Some("status_text"), Some(runtime)) => {
                    let strategy = load_strategy(&self.ctx.pacer_home)
                        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
                    let status =
                        compute_status(&self.ctx, &strategy, &StatusOptions::default(), runtime)
                            .await?;
                    let zone = self.ctx.env.get("TZ").map(String::as_str);
                    Ok(json!({"text": render_text(&status, zone)}))
                }
                (Some("strategy_terminal"), _) => {
                    pacer_session_ops::planner::open_planner_terminal(&self.ctx, &request).await
                }
                // With the core off there is no core to ask: the two probes of `setup.init`
                // run here (SW4-4). With it on they stay the core's.
                (Some("build_clis"), _) if pacer_foundation::core_off::is_off() => {
                    let ctx = self.ctx.clone();
                    tokio::task::spawn_blocking(move || build_clis(&ctx))
                        .await
                        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))
                }
                (Some("ollama_model"), _) if pacer_foundation::core_off::is_off() => {
                    let ctx = self.ctx.clone();
                    let model = tokio::task::spawn_blocking(move || {
                        pacer_endpoints::local::ollama_first_model(&ctx)
                    })
                    .await
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                    Ok(json!({ "model": model }))
                }
                _ => self.inner.call(request).await,
            }
        })
    }
}

/// `discoverBuildClis`: whether a Cursor CLI (native or a migrated Grok alias) and a Grok CLI
/// that is not the same executable are installed.
fn build_clis(ctx: &Ctx) -> Value {
    use pacer_status::cursor_cli::resolve_build_cli;
    let cursor = resolve_build_cli(ctx, None, &ctx.env, "cursor", true);
    let grok = resolve_build_cli(ctx, None, &ctx.env, "grok", true);
    let path = ctx.env.get("PATH").map(String::as_str).unwrap_or_default();
    let has_cursor = (cursor.path.is_some() && matches!(cursor.kind, Some("cursor" | "grok")))
        || pacer_doctor::env::which_in("cursor-agent", path).is_some();
    let has_grok = grok.path.is_some() && grok.kind == Some("grok") && cursor.kind != Some("grok");
    json!({ "cursor": has_cursor, "grok": has_grok })
}

/// `config.set`, with the native installer of a changed planner (`integrations: "install"`).
pub fn config_set(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(pacer_config_ops::config_set_ops::with_planner_install(
        install_planner,
        pacer_config_ops::config_writes::config_set(ctx, params),
    ))
}

fn selection(planner: &Value) -> Option<Selection> {
    Some(Selection {
        agent: planner["agent"].as_str()?.to_string(),
        account: Some(planner["account"].as_str()?.to_string()),
    })
}

/// `installPlanner` of the new planner, `uninstallPlanner` of the old one, and a second install
/// when both used the same folder (OpenCode endpoints share one, and retiring the old record may
/// remove files the new install reused).
#[allow(clippy::result_large_err)]
fn install_planner(ctx: &Ctx, old: &Value, new: &Value) -> Result<(), CoreError> {
    let (Some(old), Some(new)) = (selection(old), selection(new)) else {
        return Err(CoreError::new(
            Code::InvalidInput,
            "planner is not a runner",
        ));
    };
    plugin_skills::check(ctx)?;
    let registry = plugin_skills::registry(ctx)?;
    let engine = pacer_agent_connect::ops::engine(ctx, &registry)?;
    let records: BTreeMap<_, _> = engine
        .manifest()?
        .planners
        .keys()
        .filter_map(|key| Some((key.clone(), engine.record(key).ok().flatten()?)))
        .collect();
    let old_folder = records
        .get(&format!(
            "{}#{}",
            old.agent,
            old.account.as_deref().unwrap_or("")
        ))
        .or_else(|| records.get(&old.agent))
        .and_then(|record| record.folder.clone());
    let report = manage::install_planner(ctx, &registry, &new, None)?;
    manage::uninstall_planner(ctx, &registry, &old)?;
    if old_folder.is_some() && old_folder == report.record.folder {
        manage::install_planner(ctx, &registry, &new, None)?;
    }
    Ok(())
}
