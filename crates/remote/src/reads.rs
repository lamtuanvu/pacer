use crate::invalid;
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{CoreError, OpFuture},
    fsutil::read_json,
};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Map, Value, json};

/// Native equivalent of hostReadParts. Reading never probes SSH.
pub fn parts(ctx: &Ctx, alias: Option<&str>, status: Option<&Value>) -> Result<Value, CoreError> {
    let strategy = load_strategy(&ctx.pacer_home)?;
    let tasks: Vec<Value> = TaskStore::open(&ctx.pacer_home)
        .and_then(|mut store| store.list(&TaskFilter::default()))
        .map_err(|e| invalid(e.to_string()))?
        .into_iter()
        .filter(|t| !matches!(t["kind"].as_str(), Some("orchestrate" | "workflow-root")))
        .collect();
    let mut reach = Map::new();
    if let Some(hosts) = strategy["hosts"].as_object() {
        for (alias, host) in hosts {
            if let Some(r) = pacer_ssh::reach::read_reachability(
                ctx,
                alias,
                host["ssh"].as_str().unwrap_or(alias),
            ) {
                reach.insert(
                    alias.clone(),
                    json!({"at":r.at,"failures":r.failures,"reachable":r.reachable}),
                );
            }
        }
    }
    let stored: Value =
        read_json(&ctx.pacer_home.join("state/host-checks.json")).unwrap_or(json!({}));
    let runners: Vec<Value> = strategy["runners"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, v)| v.clone())
        .collect();
    let repos: Vec<Value> = pacer_repos::list_repos_read_only(&ctx.pacer_home)
        .iter()
        .map(|r| r.to_json())
        .collect();
    let mut out = json!({"now":ctx.now,"hosts":strategy["hosts"],"storedByAlias":stored,
        "reachabilityByAlias":reach,"jobs":pacer_jobs::store::list(ctx),"runners":runners,"repos":repos,"tasks":tasks});
    if let Some(alias) = alias {
        out["alias"] = alias.into();
        if let Some(status) = status {
            let executors = pacer_read_model::capacity::executors(
                ctx,
                &Default::default(),
                status,
                &strategy,
                &tasks,
            )
            .into_iter()
            .filter(|r| r["host"] == alias)
            .collect::<Vec<_>>();
            out["enrichment"] = json!({"executors":executors});
        }
    }
    Ok(out)
}
pub fn list(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        pacer_config_ops::host_read_ops::host_list(ctx, params, parts(ctx, None, None)?).await
    })
}
pub async fn get(ctx: &Ctx, params: Value, status: &Value) -> Result<Value, CoreError> {
    let alias = params["alias"].as_str().unwrap_or("");
    pacer_config_ops::host_read_ops::host_get(
        ctx,
        params.clone(),
        parts(ctx, Some(alias), Some(status))?,
    )
    .await
}
pub fn set(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let alias = pacer_config_ops::host_mut_ops::host_set_write(ctx, params).await?;
        pacer_config_ops::host_mut_ops::host_set_summary(parts(ctx, Some(&alias), None)?, &alias)
    })
}
