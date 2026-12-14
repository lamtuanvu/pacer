#![allow(clippy::unwrap_used, dead_code)]
use pacer_events::{EntityRow, PassView, PumpInputs, StrategyFile};
use pacer_foundation::Ctx;
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Mutex};

pub const A: &str = "t-20261210-100000-aaaa";
pub const B: &str = "t-20261210-100001-bbbb";

pub fn ctx(home: &Path, now: f64) -> Ctx {
    Ctx::with(home.to_path_buf(), home.to_path_buf(), HashMap::new(), now)
}

pub fn status(mode: &str) -> Value {
    json!({"generatedAt": 1000, "strategy": "default", "planner": "claude-code", "mode": mode,
        "providers": [{"id":"codex","verdict":"ON_PACE","installed":true,"stale":false,
                       "binding":{"usedPct":10,"pace":9.44,"resetsAt":5000,"name":"weekly"}}],
        "executors": {"ranked": [{"id":"codex","verdict":"ON_PACE"}]}})
}

pub fn task(id: &str, state: &str, created: f64) -> Value {
    json!({"id":id,"rev":1,"state":state,"createdAt":created,"title":format!("Task {id}"),
        "brief":{"repo":"/tmp/repo","goal":"Fix the thing"},"attempts":[],"executor":"codex"})
}

pub fn insert(home: &Path, task: &Value, now: f64) {
    let mut store = TaskStore::open(home).unwrap();
    store.insert(task, now).unwrap();
}

pub fn update(home: &Path, id: &str, now: f64, f: impl FnOnce(&mut Value)) {
    let mut store = TaskStore::open(home).unwrap();
    let rev = store.read(id).unwrap().unwrap()["rev"].as_i64().unwrap();
    store.update(id, rev, now, f).unwrap();
}

#[derive(Default)]
pub struct Inputs {
    pub status: Mutex<Option<Result<Value, String>>>,
    pub items: Mutex<Vec<Value>>,
    pub entities: Mutex<Vec<EntityRow>>,
    pub strategies: Mutex<Vec<StrategyFile>>,
    pub no_progress: Mutex<f64>,
    pub read_error: Mutex<Option<String>>,
}
impl Inputs {
    pub fn with_status(status: Value) -> Self {
        let inputs = Self::default();
        *inputs.status.lock().unwrap() = Some(Ok(status));
        *inputs.no_progress.lock().unwrap() = 1800.0;
        inputs
    }
}
impl PumpInputs for Inputs {
    fn status(&self, _: &Ctx) -> Result<Value, String> {
        self.status
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Ok(status("normal")))
    }
    fn title(&self, task: &Value) -> String {
        task["title"].as_str().unwrap_or("").to_owned()
    }
    fn account_model(&self, _: &Value) -> (Option<String>, Option<String>) {
        (None, None)
    }
    fn no_progress_s(&self, _: &Ctx) -> f64 {
        *self.no_progress.lock().unwrap()
    }
    fn attention(&self, _: &Ctx, _: &PassView<'_>) -> Vec<Value> {
        self.items.lock().unwrap().clone()
    }
    fn entities(&self, _: &Ctx, _: &PassView<'_>) -> Vec<EntityRow> {
        self.entities.lock().unwrap().clone()
    }
    fn attention_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<Value>, String> {
        if self.read_error.lock().unwrap().as_deref() == Some("attention") {
            return Err("attention read failed".into());
        }
        Ok(self.attention(ctx, view))
    }
    fn entities_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<EntityRow>, String> {
        if self.read_error.lock().unwrap().as_deref() == Some("entities") {
            return Err("entities read failed".into());
        }
        Ok(self.entities(ctx, view))
    }
    fn strategies(&self, _: &Ctx) -> Vec<StrategyFile> {
        self.strategies.lock().unwrap().clone()
    }
}

pub fn outbox(home: &Path) -> Vec<Value> {
    std::fs::read_to_string(home.join("link/outbox.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

pub fn types(home: &Path) -> Vec<String> {
    outbox(home)
        .iter()
        .map(|e| e["envelope"]["type"].as_str().unwrap().to_owned())
        .collect()
}
