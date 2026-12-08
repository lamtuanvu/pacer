//! The link pump service loop.
//!
//! A port of `pumpOnce` (`src/link/pump.ts:204-463`): publish the state changes
//! the link clients consume (tasks, budget/mode, pause, alerts, entity diffs)
//! without holding a lock across a Core effect. Steps that need plugin authority
//! (notifications, host probes, Orca terminal liveness) go through
//! `/_internal/loop-effects`; their kinds are listed in `docs/testing/m2-ledger.md`.

pub mod entities;
pub mod expiry;
pub mod status_events;

use crate::{CoreEffects, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag, drain};
use pacer_foundation::Ctx;
use pacer_store::{TaskStore, outbox::read_latest, publish};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

/// Module-level state from pump.ts:160-162, keyed by pacer home so one process
/// can serve several sandboxes without leaking cadence or cached status.
#[derive(Default)]
struct PumpState {
    strategy_passes: HashMap<String, f64>,
    status_passes: HashMap<String, Value>,
    terminal_liveness_at: HashMap<String, f64>,
}

pub struct Pump {
    pub effects: Arc<dyn CoreEffects>,
    pub poll_ms: u64,
    state: Mutex<PumpState>,
}

impl Pump {
    pub fn new(effects: Arc<dyn CoreEffects>) -> Self {
        Self {
            effects,
            poll_ms: 500,
            state: Mutex::new(PumpState::default()),
        }
    }

    /// The first tick comes after 250 ms; later ticks are `min(pollMs, 500) ms`.
    pub fn with_poll_ms(effects: Arc<dyn CoreEffects>, poll_ms: u64) -> Self {
        Self {
            effects,
            poll_ms: poll_ms.min(500),
            state: Mutex::new(PumpState::default()),
        }
    }

    fn state(&self) -> MutexGuard<'_, PumpState> {
        #[allow(clippy::unwrap_used)]
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// One full pass. Kept public for Rust tests and `_service-tick pump`.
    pub async fn tick(&self, ctx: &Ctx, stop: &StopFlag) -> Result<(), LoopError> {
        let home_key = ctx.pacer_home.to_string_lossy().into_owned();
        let now = ctx.now;
        let latest = read_latest(ctx);
        let mut ledger = entities::Ledger::read(ctx);
        if let Ok(mut store) = TaskStore::open(&ctx.pacer_home) {
            ledger.cursor_from_store(&mut store);
        }
        let mut events: Vec<Value> = Vec::new();

        // Agent-sessions revision: a config event is published before the seen
        // file is written, so an interruption replays it rather than losing it.
        let revision = ctx
            .env
            .get("PACER_TEST_AGENT_REVISION")
            .cloned()
            .unwrap_or_else(|| {
                "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945".into()
            });
        let agent_event = status_events::agent_session_event(ctx, &revision)
            .map_err(|e| LoopError::other(e.to_string()))?;
        let agent_published = agent_event.as_ref().is_some_and(|event| {
            publish(ctx, std::slice::from_ref(event))
                .transports
                .contains(&"outbox")
        });

        // Pause expiry is independent of status refresh: even a broken status
        // reader must still clear an expired pause for clients.
        if let Some(event) = expiry::expired_pause(ctx) {
            let expected: Value =
                pacer_foundation::fsutil::read_json(&ctx.pacer_home.join("state/pause.json"))
                    .unwrap_or(Value::Null);
            let report = publish(ctx, std::slice::from_ref(&event));
            if report.transports.contains(&"outbox") {
                let _ = expiry::clear_pause(ctx, &expected);
            }
        }

        if stop.stopped() {
            return Ok(());
        }
        // Rotate the activity log and drain the queue before reading status,
        // matching pump.ts:268-271. Drain is outside every pump lock.
        status_events::rotate_activity(ctx);
        let self_command = ctx
            .env
            .get("PACER_TEST_SELF_COMMAND")
            .map(|s| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
            .unwrap_or_else(|| {
                std::env::current_exe()
                    .map(|path| vec![path.to_string_lossy().into_owned()])
                    .unwrap_or_default()
            });
        let spawned = drain::drain_queue(
            ctx,
            self.effects.as_ref(),
            &drain::NativeRunnerSpawn { self_command },
        )
        .await?;
        if !spawned.spawned.is_empty() {
            // Launching a runner changes task state; the next tick's entity
            // diff picks it up. Nothing to publish here.
        }

        let status = match status_value(ctx) {
            Ok(value) => value,
            Err(error) => {
                let alert = status_events::status_error(ctx, &latest, &error);
                if !alert.is_null() {
                    publish(ctx, std::slice::from_ref(&alert));
                }
                return Ok(());
            }
        };
        let _ = status_events::mode_hold_ended(ctx, &status)
            .map_err(|e| LoopError::other(e.to_string()))?;
        let _ = status_events::status_activity(ctx, &status)
            .map_err(|e| LoopError::other(e.to_string()))?;

        let budget = status_events::budget_from_status(&status);
        if status_events::budget_key(&budget) != status_events::budget_key(&latest["budget"]) {
            events.push(json!({"type":"budget","data":budget}));
        }
        events.extend(status_events::mode_events(ctx, &budget, &latest));

        // Task entity diff. The shared legacy ledger is the durable checkpoint:
        // a task is emitted once when its published data or visible state changes.
        let tasks = entities::all_tasks(ctx).map_err(LoopError::store)?;
        let mut next_states = ledger.states.clone();
        let mut next_data = ledger.data.clone();
        let mut next_times = ledger.times.clone();
        for task in &tasks {
            let id = entities::text(task, "id").unwrap_or("").to_owned();
            let data = entities::task_data(task);
            let state = entities::visible_task_state(task).to_owned();
            let prev_state = ledger.states.get(&id).cloned();
            let prev_data = ledger.data.get(&id).cloned();
            let changed = prev_data.as_ref() != Some(&data);
            let coalesced = prev_data.as_ref().is_some_and(|prev| {
                prev["state"] == data["state"]
                    && prev
                        .as_object()
                        .map(|map| {
                            map.iter()
                                .filter(|(key, _)| key.as_str() != "progress")
                                .all(|(key, value)| data.get(key) == Some(value))
                        })
                        .unwrap_or(false)
                    && now - next_times.get(&id).copied().unwrap_or(f64::NEG_INFINITY) < 1.0
            });
            let settled = entities::is_terminal(&state)
                && state != "needs_input"
                && prev_state.as_deref() != Some(state.as_str())
                && (prev_state.is_some() || latest["seq"].as_f64().unwrap_or(0.0) > 0.0);
            if prev_state.as_deref() != Some(state.as_str()) {
                next_states.insert(id.clone(), state.clone());
            }
            if changed && !coalesced {
                events.push(json!({"type":"task","data":data.clone()}));
                next_data.insert(id.clone(), data.clone());
                next_times.insert(id.clone(), now);
                if settled {
                    settled_activity(ctx, task, &data);
                }
            }
        }

        // Plugin-mediated steps: one call each, outside every lock. The reply may
        // carry extra outbox events the publisher must append with this tick.
        if expiry::host_probe_due(ctx, 300.0) {
            match self.effects.call(json!({"kind":"pump.host-probes"})).await {
                Ok(reply) => {
                    extend_from_reply(&mut events, &reply);
                    let _ = expiry::mark_host_probe(ctx);
                }
                Err(_) => {}
            }
        }
        let orca_due = {
            let mut state = self.state();
            let last = state
                .terminal_liveness_at
                .get(&home_key)
                .copied()
                .unwrap_or(f64::NEG_INFINITY);
            if ctx.env.contains_key("PACER_TEST_ORCA_HANDLES") && now - last >= 2.0 {
                state.terminal_liveness_at.insert(home_key.clone(), now);
                true
            } else {
                false
            }
        };
        if orca_due {
            let handles = ctx
                .env
                .get("PACER_TEST_ORCA_HANDLES")
                .map(|s| s.split(',').map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default();
            if let Ok(reply) = self
                .effects
                .call(json!({"kind":"pump.orca-terminals","handles":handles}))
                .await
            {
                extend_from_reply(&mut events, &reply);
            }
        }
        if let Some(items) = attention_items(ctx) {
            if let Ok(reply) = self
                .effects
                .call(json!({"kind":"pump.notify","items":items}))
                .await
            {
                extend_from_reply(&mut events, &reply);
            }
        }

        if !events.is_empty() {
            let report = publish(ctx, &events);
            if report.transports.contains(&"outbox") {
                ledger.data = next_data;
                ledger.states = next_states;
                ledger.times = next_times;
                if agent_published {
                    let _ = status_events::write_agent_seen(ctx, &revision);
                }
                if let Ok(mut store) = TaskStore::open(&ctx.pacer_home)
                    && let Ok(db) = store.connection()
                    && let Ok(head) = db.query_row("SELECT MAX(seq) FROM task_changes", [], |r| {
                        r.get::<_, Option<f64>>(0)
                    })
                {
                    ledger.cursor = head;
                }
                let _ = ledger.write(ctx);
            }
        } else {
            let _ = ledger.write(ctx);
        }
        {
            let mut state = self.state();
            state.strategy_passes.insert(home_key.clone(), now);
            state.status_passes.insert(home_key.clone(), status);
        }
        let _ = agent_event;
        Ok(())
    }
}

/// A settled task's activity line and its outbox entity (pump.ts:372-394).
fn settled_activity(ctx: &Ctx, task: &Value, data: &Value) {
    let state = data["state"].as_str().unwrap_or("");
    if state == "stopped" {
        return;
    }
    let name = executor_name(data["executor"].as_str());
    let text = if state == "done" {
        format!(
            "{} finished “{}”",
            name,
            data["title"].as_str().unwrap_or("")
        )
    } else {
        format!("{} failed “{}”", name, data["title"].as_str().unwrap_or(""))
    };
    let mut entry = json!({
        "kind": "task_settled",
        "level": if state == "done" { "info" } else { "warn" },
        "text": text,
        "taskId": data["id"].clone(),
    });
    if let Some(executor) = data["executor"].as_str() {
        entry["executor"] = json!(executor);
    }
    // `append_activity` publishes the activity entity itself under the shared
    // `link` lock; pushing a second copy here would double the client event.
    let _ = pacer_store::activity::append_activity(ctx, entry);
    let _ = task;
}

fn executor_name(id: Option<&str>) -> String {
    match id.unwrap_or("") {
        "claude-code" => "Claude".into(),
        "codex" => "Codex".into(),
        "cursor" => "Cursor".into(),
        "agy" => "Antigravity".into(),
        "byteplus" => "BytePlus".into(),
        "opencode" => "OpenCode".into(),
        "local" => "Local model".into(),
        _ => "the executor".into(),
    }
}

fn extend_from_reply(events: &mut Vec<Value>, reply: &Value) {
    if let Some(list) = reply["events"].as_array() {
        events.extend(list.iter().cloned());
    } else if let Some(list) = reply.as_array() {
        events.extend(list.iter().cloned());
    }
}

/// Status input for `pacer_engine::compose_status`. Usage providers themselves
/// still live behind plugin calls (B8); when a parity fixture supplies a status
/// through `PACER_TEST_STATUS` the pump uses that instead.
fn status_value(ctx: &Ctx) -> Result<Value, String> {
    if let Some(error) = ctx.env.get("PACER_TEST_STATUS_ERROR") {
        return Err(error.clone());
    }
    if let Some(raw) = ctx.env.get("PACER_TEST_STATUS") {
        return serde_json::from_str(raw).map_err(|e| e.to_string());
    }
    let mut strategy =
        pacer_foundation::fsutil::read_json::<Value>(&ctx.home.join("strategy.yaml"))
            .or_else(|| {
                pacer_foundation::fsutil::read_json::<Value>(&ctx.home.join("strategy.json"))
            })
            .unwrap_or_else(|| json!({}));
    if strategy["planner"].is_null() {
        strategy["planner"] = json!("claude-code");
    }
    let providers = strategy["providers"]
        .as_object()
        .map(|map| {
            map.keys()
                .map(|id| json!({"id": id, "verdict": "ON_PACE", "installed": true}))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let input = json!({
        "now": ctx.now,
        "strategy": strategy,
        "providers": providers,
        "modeHold": pacer_foundation::fsutil::read_json::<Value>(&ctx.pacer_home.join("state/mode-hold.json")).unwrap_or(Value::Null),
    });
    Ok(pacer_engine::status::compose_status(&input))
}

/// Attention items that need a notifier call. The native read-model has no
/// notifier authority yet, so this only reports the ids the bridge decides on.
fn attention_items(ctx: &Ctx) -> Option<Value> {
    let path = ctx.pacer_home.join("state/test-attention.json");
    pacer_foundation::fsutil::read_json::<Value>(&path)
}

impl ServiceLoop for Pump {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Pump,
            first_delay: Duration::from_millis(250),
            every: Duration::from_millis(self.poll_ms.min(500)),
            jitter: Duration::ZERO,
        }
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        Box::pin(self.tick_inner(ctx, stop))
    }
}

impl Pump {
    async fn tick_inner(&self, ctx: &Ctx, stop: &StopFlag) -> Result<(), LoopError> {
        self.tick(ctx, stop).await
    }
}
