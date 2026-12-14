//! The `pump` loop (S1.13): publishes task, budget, mode, alert, pause and entity events to the
//! link outbox that `/v3/events` serves, and delivers notifications. Registered with the
//! service's scheduler when the core is off; while the core runs, its own pump keeps the outbox.
//! The loop is blocking, as the contract requires; the async status cache is read through the
//! service's Tokio `Handle`.
use pacer_events::{EntityRow, OsNotifier, PassView, Pump, PumpInputs, TickOpts};
use pacer_foundation::Ctx;
use pacer_read_model::{
    Probes, ReadModel, SessionProbe, SnapshotInput, StatusInput, tasks as model_tasks,
};
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, StopPhase, TickCx, TickReport};
use pacer_status::cache::StatusCache;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::runtime::Handle;

pub(super) struct ServeInputs {
    cache: Arc<StatusCache>,
    handle: Handle,
    model: Mutex<ReadModel>,
    last: Mutex<Option<Value>>,
}

impl ServeInputs {
    fn model_snapshot(&self, ctx: &Ctx, status: &Value) -> Result<Value, String> {
        let probes = Probes {
            setup: json!({"items": []}),
            policy: Value::Null,
            machine: json!({}),
            service: json!({}),
            // `desktopUpdateStatuses`: the native runtime's statuses, when one is registered.
            desktop_updates: pacer_desktop_update::ops::runtime(&ctx.pacer_home)
                .map(|runtime| runtime.list_statuses())
                .unwrap_or_default(),
            service_installed: false,
            can_pair: false,
            sessions: SessionProbe::default(),
        };
        let input = SnapshotInput::new(&probes, StatusInput::Provided(status.clone()));
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        let result = model.snapshot(ctx, input, chrono_tz::UTC, &|pid| {
            pid > 0 && pacer_events::task_data::pid_alive(pid)
        });
        result
            .map(|r| r.snapshot)
            .map_err(|error| error.to_string())
    }
    fn snapshot_for(&self, ctx: &Ctx, status: &Value) -> Result<Value, String> {
        let snapshot = self.model_snapshot(ctx, status);
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = snapshot.as_ref().ok().cloned();
        snapshot
    }
}

impl PumpInputs for ServeInputs {
    fn status(&self, _: &Ctx) -> Result<Value, String> {
        self.handle
            .block_on(self.cache.get())
            .map_err(|error| error.message)
    }
    fn title(&self, task: &Value) -> String {
        model_tasks::task_data(task, &|_| false)["title"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }
    fn account_model(&self, task: &Value) -> (Option<String>, Option<String>) {
        let row = model_tasks::task_data(task, &|_| false);
        let text = |key: &str| row[key].as_str().map(str::to_owned);
        (text("account"), text("model"))
    }
    fn no_progress_s(&self, ctx: &Ctx) -> f64 {
        let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
        let execution = strategy.as_ref().map(|s| &s["execution"]);
        // As in TypeScript, no key means no stall detection (zero disables it).
        execution
            .and_then(|e| e["no_progress_min"].as_f64())
            .map_or(0.0, |minutes| minutes * 60.0)
    }
    fn attention_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<Value>, String> {
        let snapshot = self.snapshot_for(ctx, view.status)?;
        snapshot["attention"]
            .as_array()
            .cloned()
            .ok_or_else(|| "snapshot attention is missing".into())
    }
    fn entities_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<EntityRow>, String> {
        let cached = self.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let snapshot = match cached {
            Some(snapshot) => snapshot,
            None => self.model_snapshot(ctx, view.status)?,
        };
        let mut rows = vec![EntityRow {
            kind: "planner".into(),
            id: "planner".into(),
            value: snapshot["planner"].clone(),
        }];
        let mut each = |kind: &str, key: &str, id: &str| {
            for value in snapshot[key].as_array().into_iter().flatten() {
                rows.push(EntityRow {
                    kind: kind.into(),
                    id: value[id].as_str().unwrap_or("").to_owned(),
                    value: value.clone(),
                });
            }
        };
        each("executor", "executors", "id");
        each("account", "accounts", "name");
        each("host", "hosts", "alias");
        each("repo", "repos", "key");
        for item in view.attention {
            rows.push(EntityRow {
                kind: "attention".into(),
                id: item["id"].as_str().unwrap_or("").to_owned(),
                value: item.clone(),
            });
        }
        rows.push(EntityRow {
            kind: "counts".into(),
            id: "counts".into(),
            value: snapshot["counts"].clone(),
        });
        Ok(rows)
    }
    fn strategies(&self, ctx: &Ctx) -> Vec<pacer_events::StrategyFile> {
        let home = &ctx.pacer_home;
        let names = pacer_config::strategy::list_strategies(home).unwrap_or_default();
        names
            .into_iter()
            .filter_map(|name| {
                let show = pacer_config::strategy::show_strategy(home, &name).ok()?;
                let path = if name == "default" {
                    home.join("strategy.yaml")
                } else {
                    home.join("strategies").join(format!("{name}.yaml"))
                };
                let revision = std::fs::metadata(&path)
                    .ok()
                    .map(|m| {
                        use std::os::unix::fs::MetadataExt;
                        format!("{}:{}{:09}", m.ino(), m.mtime(), m.mtime_nsec())
                    })
                    .unwrap_or_default();
                Some(pacer_events::StrategyFile {
                    summary: show["summary"].as_str().unwrap_or("").to_owned(),
                    yaml: show["yaml"].as_str().unwrap_or("").to_owned(),
                    revision,
                    name,
                })
            })
            .collect()
    }
}

pub(super) struct PumpLoop {
    pump: Pump,
    ctx: Ctx,
}

impl PumpLoop {
    pub(super) fn new(cache: Arc<StatusCache>, handle: Handle, ctx: Ctx) -> Self {
        let inputs = Arc::new(ServeInputs {
            cache,
            handle,
            model: Mutex::new(ReadModel::new()),
            last: Mutex::new(None),
        });
        Self {
            pump: Pump::new(inputs, Arc::new(OsNotifier::new())),
            ctx,
        }
    }
}

impl Loop for PumpLoop {
    fn name(&self) -> LoopName {
        LoopName::new("pump")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_millis(500))
            .first_delay(Duration::from_millis(250))
            .deadline(Duration::from_secs(10))
            .phase(StopPhase::Publish)
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let ctx = self.ctx.at_now();
        self.pump
            .tick(
                &ctx,
                TickOpts {
                    poll: true,
                    reconcile: false,
                },
            )
            .map(|_| TickReport::done())
            .map_err(LoopError::msg)
    }
}

#[cfg(test)]
#[path = "tests/pump_loop.rs"]
mod tests;
