//! Task reads and the event feed for policy plugins (S2.13), from the same projections the
//! public `task.get`, `task.list` and event operations use. Engine-owned kinds are hidden
//! from plugins, as in the TypeScript host.

use pacer_core_stdio::stdio_events::{local_zone, pid_alive};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::EventBatch;
use pacer_plugin_registry::{Observations, seams::BoxFuture};
use pacer_read_model::events::events_since;
use pacer_store::TaskStore;
use pacer_task_ops::{
    session_ops::{native_session_probe_parts, task_list},
    task_get_ops::task_get,
};
use serde_json::{Value, json};

pub struct ServiceObservations;

fn hidden(kind: &Value) -> bool {
    matches!(kind.as_str(), Some("orchestrate" | "workflow-root"))
}

fn text(error: CoreError) -> String {
    error.message
}

impl Observations for ServiceObservations {
    fn task<'a>(&'a self, ctx: &'a Ctx, id: &'a str) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            match task_get(ctx, json!({"id": id})).await {
                Ok(detail) if hidden(&detail["kind"]) => Ok(json!({"task": null})),
                Ok(detail) => Ok(json!({"task": detail})),
                Err(e) if e.code == Code::NotFound => Ok(json!({"task": null})),
                Err(e) => Err(text(e)),
            }
        })
    }

    fn tasks<'a>(
        &'a self,
        ctx: &'a Ctx,
        states: Option<Vec<String>>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let mut params = json!({"limit": limit});
            if let Some(states) = states {
                params["states"] = json!(states);
            }
            let probe = native_session_probe_parts(ctx).map_err(text)?;
            let page = task_list(ctx, params, probe).await.map_err(text)?;
            let tasks: Vec<Value> = page["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| !hidden(&t["kind"]))
                .cloned()
                .collect();
            Ok(json!({"tasks": tasks}))
        })
    }

    fn events(&self, ctx: &Ctx, cursor: u64) -> Result<EventBatch, String> {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| e.to_string())?;
        let now = ctx.at_now();
        let batch = events_since(
            &now,
            cursor as f64,
            &mut store,
            local_zone(&now),
            &pid_alive,
        )
        .map_err(|e| e.to_string())?;
        Ok(EventBatch {
            events: batch["events"].as_array().cloned().unwrap_or_default(),
            last: batch["last"].as_f64().map_or(0, |n| n as u64),
            reset: batch["reset"] == true,
        })
    }
}
