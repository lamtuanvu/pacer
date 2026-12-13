//! The message writes' effects, in process: the native [`Bridge`] for `msg.send`, `msg.confirm`,
//! `msg.close` and `msg.wait` (it replaces the Core bridge when the core is off).
use crate::{Source, deliver, open};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_messaging_ops::msg_writes::Bridge;
use pacer_store::messages;
use serde_json::{Value, json};

/// Runs every effect in this process.
pub struct NativeBridge {
    pub ctx: Ctx,
}

/// The task's read-model row, so clients update now rather than at the next pump.
pub(crate) fn task_event(task: &Value) -> Value {
    json!({"type": "task", "data": pacer_read_model::tasks::task_data(task, &|_| false)})
}

pub(crate) fn publish_task(ctx: &Ctx, task: &Value) {
    pacer_store::publish(ctx, &[task_event(task)]);
}

/// `notifyMessage`: the message entity; a message to or from the human also republishes its
/// task, whose row carries the unread count.
pub(crate) fn publish_message(ctx: &Ctx, m: &Value) {
    let mut events =
        vec![json!({"type": "entity", "data": {"kind": "message", "id": m["id"], "value": m}})];
    let human = m["to"] == "human" || m["from"] == "human";
    if human
        && let Some(id) = m["taskId"].as_str()
        && let Ok(mut store) = open(ctx)
        && let Ok(Some(task)) = store.read(id)
    {
        events.push(task_event(&task));
    }
    pacer_store::publish(ctx, &events);
}

fn publish_tasks(ctx: &Ctx, ids: &[Value]) {
    let Ok(mut store) = open(ctx) else {
        return;
    };
    let mut seen: Vec<&str> = Vec::new();
    let mut events = Vec::new();
    for id in ids.iter().filter_map(Value::as_str) {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        if let Ok(Some(task)) = store.read(id) {
            events.push(task_event(&task));
        }
    }
    if !events.is_empty() {
        pacer_store::publish(ctx, &events);
    }
}

fn invalid() -> CoreError {
    CoreError::new(Code::InvalidInput, "message effect required")
}

impl NativeBridge {
    async fn run(&self, request: Value) -> Result<Value, CoreError> {
        let ctx = self.ctx.clone();
        match request["kind"].as_str() {
            Some("deliver") => {
                let to = request["to"].as_str().ok_or_else(invalid)?.to_owned();
                let message = request["message"].as_str().map(str::to_owned);
                tokio::task::spawn_blocking(move || {
                    let m = match &message {
                        Some(id) => {
                            messages::get(&mut open(&ctx)?, id).map_err(crate::store_error)?
                        }
                        None => None,
                    };
                    deliver(&ctx, &to, m.as_ref(), Source::default())
                })
                .await
                .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
            }
            Some("notify") => {
                let id = request["id"].as_str().ok_or_else(invalid)?.to_owned();
                tokio::task::spawn_blocking(move || {
                    if let Ok(Some(m)) = open(&ctx)
                        .and_then(|mut s| messages::get(&mut s, &id).map_err(crate::store_error))
                    {
                        publish_message(&ctx, &m);
                    }
                })
                .await
                .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                Ok(json!({"ok": true}))
            }
            Some("publish") => {
                let ids = request["taskIds"].as_array().cloned().ok_or_else(invalid)?;
                tokio::task::spawn_blocking(move || publish_tasks(&ctx, &ids))
                    .await
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                Ok(json!({"ok": true}))
            }
            // `msg.close` releases a worktree kept only for messages, as a verdict does, and
            // honours `execution.auto_clean` like every other door.
            Some("clean") => {
                let ids: Vec<String> = request["id"]
                    .as_str()
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                tokio::task::spawn_blocking(move || {
                    pacer_cleanup::auto_clean_bounded(&ctx, &ids, pacer_cleanup::bounded::REQUEST)
                })
                .await
                .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                Ok(json!({}))
            }
            _ => Err(invalid()),
        }
    }
}

impl Bridge for NativeBridge {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(self.run(request))
    }
}
