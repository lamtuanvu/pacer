//! Slots and capacity (R21, `src/engine/slots.ts`, `src/tasks/capacity.ts`).
//!
//! A slot is held by a `running` task, or a `needs_input` task with a live worker and no
//! `retriedBy`. Limits apply in order: the runner's `max_tasks` (default 1), its host, the
//! strategy's `local_max_tasks`, then the machine guard. Reasons: `no_slot`,
//! `machine_memory_pressure`, `machine_load`.
use crate::{
    machine::{Guard, Limits, Signals, machine_guard},
    runner::{resolve_runner, runner_host, truthy},
};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Local tasks that run at once when `execution.local_max_tasks` is unset (`DEFAULT_LOCAL_MAX_TASKS`).
pub const DEFAULT_LOCAL_MAX_TASKS: usize = 3;

/// Task states that can hold a slot.
pub const SLOT_STATES: &[&str] = &["running", "needs_input"];

/// Whether a task occupies an executor slot (`holdsSlot`).
pub fn holds_slot(task: &Value) -> bool {
    task["state"] == "running"
        || (task["state"] == "needs_input" && truthy(&task["live"]) && !truthy(&task["retriedBy"]))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SlotUse {
    pub by_executor: HashMap<String, usize>,
    pub by_host: HashMap<String, usize>,
    pub local: usize,
}

impl SlotUse {
    /// `slotUse(tasks)`: a synthetic `workflow-root` never holds a local slot.
    pub fn from_tasks(tasks: &[Value]) -> Self {
        let mut out = Self::default();
        for task in tasks {
            if !holds_slot(task) || task["kind"] == "workflow-root" {
                continue;
            }
            let executor = task
                .pointer("/run/executor")
                .and_then(Value::as_str)
                .or_else(|| task.get("executor").and_then(Value::as_str))
                .filter(|id| !id.is_empty());
            if let Some(id) = executor {
                *out.by_executor.entry(id.into()).or_default() += 1;
            }
            let host = task
                .pointer("/run/host")
                .and_then(Value::as_str)
                .or_else(|| executor.and_then(runner_host))
                .filter(|h| !h.is_empty());
            match host {
                Some(host) => *out.by_host.entry(host.into()).or_default() += 1,
                None => out.local += 1,
            }
        }
        out
    }

    pub fn to_json(&self) -> Value {
        json!({"byExecutor": self.by_executor, "byHost": self.by_host, "local": self.local})
    }

    pub fn from_json(value: &Value) -> Self {
        let counts = |key: &str| -> HashMap<String, usize> {
            value[key]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0) as usize))
                .collect()
        };
        Self {
            by_executor: counts("byExecutor"),
            by_host: counts("byHost"),
            local: value["local"].as_u64().unwrap_or(0) as usize,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotLimits {
    pub executor: usize,
    pub host: Option<usize>,
    /// The cap local runners share; `None` for remote runners or when none is set.
    pub local: Option<usize>,
}

/// `slotLimit`: `max_tasks`, else the host's, else 1.
pub fn slot_limit(strategy: &Value, runner_id: &str) -> SlotLimits {
    let runner = resolve_runner(strategy, runner_id);
    let host = runner
        .and_then(|r| r["host"].as_str())
        .and_then(|host| strategy["hosts"][host]["maxTasks"].as_u64())
        .map(|n| n as usize);
    let executor = runner
        .and_then(|r| r["maxTasks"].as_u64())
        .map(|n| n as usize)
        .or(host)
        .unwrap_or(1);
    // Unset is the default cap (`DEFAULT_LOCAL_MAX_TASKS`); "unlimited" opts out.
    let local = host
        .is_none()
        .then(|| match &strategy["execution"]["local_max_tasks"] {
            Value::Null => Some(DEFAULT_LOCAL_MAX_TASKS),
            v if v == "unlimited" => None,
            v => v.as_u64().map(|n| n as usize),
        });
    SlotLimits {
        executor,
        host,
        local: local.flatten(),
    }
}

/// `localMachineGuard`: remote runners keep their host's limits.
pub fn local_machine_guard(strategy: &Value, runner_id: &str, signals: &Signals) -> Option<Guard> {
    if resolve_runner(strategy, runner_id).is_some_and(|r| truthy(&r["host"])) {
        return None;
    }
    machine_guard(&Limits::from_strategy(strategy), signals)
}

/// Why a runner cannot take another task now.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// A hard cap: `limit` is `executor`, `host` or `machine`.
    NoSlot {
        limit: &'static str,
        used: usize,
        max: usize,
        text: String,
    },
    /// The machine guard holds fresh starts.
    Machine(Guard),
}

impl Block {
    /// `slotBlock`'s text.
    pub fn text(&self) -> String {
        match self {
            Self::NoSlot { text, .. } => text.clone(),
            Self::Machine(guard) => format!("this machine waits: {}", guard.detail),
        }
    }

    /// The queue reason and its facts (`queueCapacity`).
    pub fn queue_json(&self) -> Value {
        match self {
            Self::NoSlot {
                limit, used, max, ..
            } => {
                json!({"reason": "no_slot", "limit": limit, "capacity": {"used": used, "max": max}})
            }
            Self::Machine(guard) => {
                json!({"reason": guard.code(), "limit": "machine", "detail": guard.detail,
                    "machine": guard.machine})
            }
        }
    }
}

fn display(id: &str) -> String {
    pacer_config::strategy::display_name(id)
}

/// `slotBlock(strategy, id, use, {guard})`. The machine guard applies only with `signals`: it
/// gates fresh starts, never retries, previews or admission.
pub fn slot_block(
    strategy: &Value,
    runner_id: &str,
    use_: &SlotUse,
    signals: Option<&Signals>,
) -> Option<Block> {
    let runner = resolve_runner(strategy, runner_id);
    let id = runner.and_then(|r| r["id"].as_str()).unwrap_or(runner_id);
    let limit = slot_limit(strategy, runner_id);
    let used = use_.by_executor.get(id).copied().unwrap_or(0);
    if used >= limit.executor {
        return Some(Block::NoSlot {
            limit: "executor",
            used,
            max: limit.executor,
            text: format!("{} busy ({used}/{})", display(id), limit.executor),
        });
    }
    if let (Some(host), Some(max)) = (runner.and_then(|r| r["host"].as_str()), limit.host) {
        let used = use_.by_host.get(host).copied().unwrap_or(0);
        if used >= max {
            return Some(Block::NoSlot {
                limit: "host",
                used,
                max,
                text: format!("{host} busy ({used}/{max})"),
            });
        }
    }
    if let Some(max) = limit.local
        && use_.local >= max
    {
        return Some(Block::NoSlot {
            limit: "machine",
            used: use_.local,
            max,
            text: format!("this machine busy ({}/{max})", use_.local),
        });
    }
    signals
        .and_then(|s| local_machine_guard(strategy, runner_id, s))
        .map(Block::Machine)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::machine::Pressure;

    fn strategy(execution: Value) -> Value {
        json!({
            "runners": {"claude-code": {"id": "claude-code", "agent": "claude-code"},
                "codex": {"id": "codex", "agent": "codex", "maxTasks": 2},
                "codex@box": {"id": "codex@box", "agent": "codex", "host": "box"}},
            "runnerAliases": {},
            "accounts": {},
            "hosts": {"box": {"maxTasks": 3}},
            "execution": execution,
        })
    }

    fn running(executor: &str) -> Value {
        json!({"state": "running", "executor": executor, "kind": "feature"})
    }

    #[test]
    fn needs_input_holds_a_slot_only_while_live_and_unretried() {
        let tasks = [
            json!({"state": "needs_input", "live": true, "executor": "codex"}),
            json!({"state": "needs_input", "live": true, "retriedBy": "t2", "executor": "codex"}),
            json!({"state": "needs_input", "executor": "codex"}),
            json!({"state": "running", "executor": "codex", "kind": "workflow-root"}),
            json!({"state": "queued", "executor": "codex"}),
            running("codex@box"),
        ];
        let used = SlotUse::from_tasks(&tasks);
        assert_eq!(used.by_executor.get("codex"), Some(&1));
        assert_eq!(used.by_host.get("box"), Some(&1));
        assert_eq!(used.local, 1);
        assert_eq!(SlotUse::from_json(&used.to_json()), used);
    }

    #[test]
    fn limits_follow_executor_then_host_then_local() {
        let s = strategy(json!({"local_max_tasks": 4}));
        assert_eq!(
            slot_limit(&s, "claude-code"),
            SlotLimits {
                executor: 1,
                host: None,
                local: Some(4)
            }
        );
        assert_eq!(slot_limit(&s, "codex").executor, 2);
        assert_eq!(
            slot_limit(&s, "codex@box"),
            SlotLimits {
                executor: 3,
                host: Some(3),
                local: None
            }
        );
    }

    #[test]
    fn blocks_name_the_executor_then_the_machine() {
        let s = strategy(json!({"local_max_tasks": 1}));
        let one = SlotUse::from_tasks(&[running("codex")]);
        let block = slot_block(&s, "claude-code", &one, None).expect("blocked");
        assert_eq!(block.text(), "this machine busy (1/1)");
        assert_eq!(
            block.queue_json(),
            json!({"reason": "no_slot", "limit": "machine", "capacity": {"used": 1, "max": 1}})
        );
        let busy = SlotUse::from_tasks(&[running("claude-code")]);
        let block = slot_block(&s, "claude-code", &busy, None).expect("blocked");
        assert_eq!(block.text(), "Claude busy (1/1)");
        assert_eq!(block.queue_json()["limit"], "executor");
        assert!(slot_block(&s, "claude-code", &SlotUse::default(), None).is_none());
    }

    #[test]
    fn the_machine_guard_applies_only_to_fresh_local_starts() {
        let s = strategy(json!({}));
        let critical = Signals {
            memory_pressure: Some(Pressure::Critical),
            load_per_core: None,
        };
        let none = SlotUse::default();
        let block = slot_block(&s, "claude-code", &none, Some(&critical)).expect("held");
        assert_eq!(block.text(), "this machine waits: memory pressure critical");
        assert_eq!(block.queue_json()["reason"], "machine_memory_pressure");
        assert!(slot_block(&s, "claude-code", &none, None).is_none());
        assert!(slot_block(&s, "codex@box", &none, Some(&critical)).is_none());
    }
}
