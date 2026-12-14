//! What the service supplies to the pump. Layers 2-7 never reach the runtime or the plugin
//! host (design §3.1): status, titles, attention and entity rows come in as one trait object.
use pacer_foundation::Ctx;
use serde_json::Value;
use std::collections::BTreeMap;

/// One entity row (`planner`, `executor`, `account`, `host`, `repo`, `attention`, `counts`).
#[derive(Clone, Debug)]
pub struct EntityRow {
    pub kind: String,
    pub id: String,
    pub value: Value,
}

/// A saved strategy file, for the `strategySaved-<name>` alert.
#[derive(Clone, Debug)]
pub struct StrategyFile {
    pub name: String,
    pub summary: String,
    /// Changes whenever the file is replaced, even with identical bytes (inode and mtime).
    pub revision: String,
    pub yaml: String,
}

/// The tasks one pass looked at, with the status it used.
pub struct PassView<'a> {
    pub tasks: &'a [Value],
    pub status: &'a Value,
    /// FIX13: running tasks past `no_progress_min`, task id to the time of their last progress.
    pub stalls: &'a BTreeMap<String, f64>,
    /// A full pass (every 15 s, or a reconcile), not only the tasks that changed.
    pub pass: bool,
    /// The attention items of this pass, stalled ones included (empty while they are derived).
    pub attention: &'a [Value],
}

pub trait PumpInputs: Send + Sync {
    /// The composed status (`computeStatus`). An error becomes the `status-error` alert.
    fn status(&self, ctx: &Ctx) -> Result<Value, String>;
    /// `taskTitle`.
    fn title(&self, task: &Value) -> String;
    /// `taskAccountModel`.
    fn account_model(&self, task: &Value) -> (Option<String>, Option<String>);
    /// `execution.no_progress_min` in seconds; zero when unset, which disables stall detection.
    fn no_progress_s(&self, _ctx: &Ctx) -> f64 {
        0.0
    }
    /// Attention items, as the read model derives them. The pump adds the stalled items.
    fn attention(&self, _ctx: &Ctx, _view: &PassView<'_>) -> Vec<Value> {
        Vec::new()
    }
    /// Fallible model boundary. A failure skips notification dispatch and entity
    /// publication; the pump retains pending notifications and retries next tick.
    fn attention_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<Value>, String> {
        Ok(self.attention(ctx, view))
    }
    /// Entity rows for a full pass.
    fn entities(&self, _ctx: &Ctx, _view: &PassView<'_>) -> Vec<EntityRow> {
        Vec::new()
    }
    fn entities_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<EntityRow>, String> {
        Ok(self.entities(ctx, view))
    }
    fn strategies(&self, _ctx: &Ctx) -> Vec<StrategyFile> {
        Vec::new()
    }
    /// The registered repository key for a task, for the activity line.
    fn repo_key(&self, _ctx: &Ctx, _task: &Value) -> Option<String> {
        None
    }
    /// `retryTargetFor`: where the panel would offer to retry a settled task.
    fn retry_target(&self, _ctx: &Ctx, _task: &Value, _status: &Value) -> Option<String> {
        None
    }
    /// Probes remote hosts, at most every 5 minutes (S2 supplies the real one).
    fn probe_hosts(&self, _ctx: &Ctx) {}
}
