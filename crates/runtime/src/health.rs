//! Loop health (design §3.2 "Health").
//!
//! The scheduler keeps one document in memory and rewrites its file (0600 in a 0700
//! directory, atomically) only when something meaningful changes: a state, an error, a restart
//! or the set of loops. A healthy tick advances the counters in memory and leaves the file
//! alone. Readers take a copy under a short mutex that is never held across I/O or a tick, so
//! reading health never waits for a loop.
//!
//! The top-level fields keep the shape the TypeScript background worker writes to
//! `state/background-worker.json` (`state`, `restarts`, `startedAt`, `lastError`,
//! `lastHeartbeatAt`, `managed`, `loops.<name>.{at,ok}`), so `pacer doctor` keeps reading it.
//! Everything else is additive.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// The whole runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeState {
    /// Created; loops not started yet.
    Starting,
    /// This process holds the lease and runs the loops.
    Running,
    /// Another process holds the lease; this one runs no loops and retries.
    Standby,
    Stopping,
    Stopped,
}

/// One loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopState {
    /// Registered; no tick has finished yet.
    Starting,
    /// The last tick succeeded.
    Ok,
    /// The last tick failed or panicked; the loop waits out its backoff.
    Backoff,
    /// A tick is running past its deadline.
    Overrun,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopHealth {
    pub state: LoopState,
    /// Milliseconds since the epoch of the last finished tick (0 before the first).
    pub at: f64,
    /// Whether the last finished tick succeeded.
    pub ok: bool,
    pub last_ok: Option<f64>,
    pub last_error: Option<String>,
    /// Finished ticks, successful or not.
    pub ticks: u64,
    /// Failed or panicked ticks, each followed by a backoff.
    pub restarts: u64,
    pub overruns: u64,
    /// Set while a tick has been waiting for a blocking thread for more than a second
    /// (milliseconds since the epoch of when it was queued); cleared when it starts.
    #[serde(default)]
    pub queued_since: Option<f64>,
    /// How long the last tick waited in the queue before it started, in milliseconds.
    #[serde(default)]
    pub last_queue_ms: u64,
    /// The longest any tick has waited in the queue, in milliseconds.
    #[serde(default)]
    pub max_queue_ms: u64,
}

impl LoopHealth {
    fn starting() -> Self {
        Self {
            state: LoopState::Starting,
            at: 0.0,
            ok: false,
            last_ok: None,
            last_error: None,
            ticks: 0,
            restarts: 0,
            overruns: 0,
            queued_since: None,
            last_queue_ms: 0,
            max_queue_ms: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub state: RuntimeState,
    pub pid: u32,
    /// Sum of the loops' restarts.
    pub restarts: u64,
    pub started_at: f64,
    pub last_error: Option<String>,
    pub last_heartbeat_at: f64,
    /// Registered loops, in registration order.
    pub managed: Vec<String>,
    pub loops: BTreeMap<String, LoopHealth>,
}

pub(crate) fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

impl Health {
    pub(crate) fn new() -> Self {
        let now = now_ms();
        Self {
            state: RuntimeState::Starting,
            pid: std::process::id(),
            restarts: 0,
            started_at: now,
            last_error: None,
            last_heartbeat_at: now,
            managed: Vec::new(),
            loops: BTreeMap::new(),
        }
    }

    pub(crate) fn add(&mut self, name: &str) {
        self.managed.push(name.to_owned());
        self.loops.insert(name.to_owned(), LoopHealth::starting());
    }

    pub(crate) fn entry(&mut self, name: &str) -> &mut LoopHealth {
        self.loops
            .entry(name.to_owned())
            .or_insert_with(LoopHealth::starting)
    }

    pub(crate) fn ok(&mut self, name: &str) {
        let now = now_ms();
        let entry = self.entry(name);
        entry.state = LoopState::Ok;
        entry.at = now;
        entry.ok = true;
        entry.last_ok = Some(now);
        entry.ticks += 1;
        self.last_heartbeat_at = now;
    }

    pub(crate) fn failed(&mut self, name: &str, error: String) {
        let now = now_ms();
        let entry = self.entry(name);
        entry.state = LoopState::Backoff;
        entry.at = now;
        entry.ok = false;
        entry.last_error = Some(error.clone());
        entry.ticks += 1;
        entry.restarts += 1;
        self.restarts += 1;
        self.last_error = Some(format!("{name}: {error}"));
        self.last_heartbeat_at = now;
    }

    pub(crate) fn overrun(&mut self, name: &str, error: String) {
        let entry = self.entry(name);
        entry.state = LoopState::Overrun;
        entry.last_error = Some(error.clone());
        entry.overruns += 1;
        self.last_error = Some(format!("{name}: {error}"));
    }

    /// A tick has been queued behind the blocking pool since `since` (`None`: it started).
    pub(crate) fn queued_since(&mut self, name: &str, since: Option<f64>) {
        self.entry(name).queued_since = since;
    }

    /// A tick started after waiting `waited` in the queue.
    pub(crate) fn queue_wait(&mut self, name: &str, waited: std::time::Duration) {
        let entry = self.entry(name);
        entry.queued_since = None;
        entry.last_queue_ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
        entry.max_queue_ms = entry.max_queue_ms.max(entry.last_queue_ms);
    }

    /// What decides whether the file is rewritten. Counters and timestamps are left out, so a
    /// healthy tick does not touch the file.
    pub(crate) fn signature(&self) -> String {
        let loops: Vec<_> = self
            .loops
            .iter()
            .map(|(name, h)| {
                (
                    name,
                    h.state,
                    h.ok,
                    &h.last_error,
                    h.restarts,
                    h.overruns,
                    h.queued_since.is_some(),
                )
            })
            .collect();
        serde_json::to_string(&(
            self.state,
            self.restarts,
            &self.last_error,
            &self.managed,
            loops,
        ))
        .unwrap_or_default()
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Where the service writes its health. Core-off it takes over the TypeScript worker's file;
/// while the TypeScript core runs (core-on) that file is the worker's, so the Rust runtime
/// writes its own beside it.
pub fn health_path(pacer_home: &Path, core_off: bool) -> PathBuf {
    let name = if core_off {
        "background-worker.json"
    } else {
        "service-loops.json"
    };
    pacer_home.join("state").join(name)
}

/// The last health the service wrote, for readers in other processes (`service.status` over
/// stdio). `None` when there is no file or it does not parse.
///
/// A crashed owner leaves its last write behind, still saying `running`. When nobody holds
/// `run/runtime.lock` the file is history: a live state is replaced by `stale` and `stale:
/// true` is added (the lease, not the recorded pid, tells who is alive: pids get reused).
pub async fn read_health(pacer_home: &Path, core_off: bool) -> Option<Value> {
    let bytes = tokio::fs::read(health_path(pacer_home, core_off))
        .await
        .ok()?;
    let mut health: Value = serde_json::from_slice(&bytes).ok()?;
    let live = matches!(
        health["state"].as_str(),
        Some("starting" | "running" | "standby" | "stopping")
    );
    if live {
        let home = pacer_home.to_path_buf();
        let free = tokio::task::spawn_blocking(move || crate::lease::RuntimeLease::is_free(&home))
            .await
            .unwrap_or(false);
        if free && let Some(fields) = health.as_object_mut() {
            fields.insert("state".into(), "stale".into());
            fields.insert("stale".into(), true.into());
        }
    }
    Some(health)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn queue_time_shows_in_health() {
        let mut health = Health::new();
        health.add("drain");
        health.queued_since("drain", Some(5.0));
        assert_eq!(health.loops["drain"].queued_since, Some(5.0));
        health.queue_wait("drain", Duration::from_millis(2500));
        let entry = &health.loops["drain"];
        assert_eq!(entry.queued_since, None);
        assert_eq!((entry.last_queue_ms, entry.max_queue_ms), (2500, 2500));
        health.queue_wait("drain", Duration::from_millis(10));
        assert_eq!(health.loops["drain"].last_queue_ms, 10);
        assert_eq!(health.loops["drain"].max_queue_ms, 2500);
    }
}
