//! Health mirror for the Rust service loops.
//!
//! The TypeScript background worker writes `state/background-worker.json`.
//! While it still runs the other loops (until B1.4), the Rust service writes
//! `state/service-loops.json` with the same shape, and `src/install/doctor.ts`
//! reads both. The file is atomically rewritten (0600 in a 0700 directory)
//! only when the meaningful state changes: a heartbeat or a repeated healthy
//! tick does not touch its mtime.

use pacer_foundation::{Ctx, fsutil};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::{Mutex, MutexGuard},
};

/// Wall-clock milliseconds, as `Date.now()` in the TypeScript writer.
pub fn now_ms(ctx: &Ctx) -> f64 {
    ctx.now * 1000.0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LoopHealth {
    /// Milliseconds since the Unix epoch of this loop's last recorded tick.
    pub at: f64,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub state: String,
    pub restarts: u64,
    pub started_at: f64,
    pub last_error: Option<String>,
    pub last_heartbeat_at: f64,
    pub loops: BTreeMap<String, LoopHealth>,
    pub managed: Vec<String>,
    /// The last written signature. Not part of the on-disk document.
    #[serde(skip)]
    last_signature: String,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            state: "stopped".into(),
            restarts: 0,
            started_at: 0.0,
            last_error: None,
            last_heartbeat_at: 0.0,
            loops: BTreeMap::new(),
            managed: Vec::new(),
            #[allow(clippy::unwrap_used)]
            last_signature: String::new(),
        }
    }
}

impl Health {
    /// The initial "starting" document, before the first tick completes.
    pub fn starting(managed: Vec<String>, at_ms: f64) -> Self {
        let mut health = Self::default();
        health.state = "starting".into();
        health.started_at = at_ms;
        health.last_heartbeat_at = at_ms;
        health.managed = managed;
        health
    }

    /// Record one loop tick. Timestamps advance in memory but do not by
    /// themselves cause a disk write (see `signature`).
    pub fn record(&mut self, name: &str, ok: bool, error: Option<String>, at_ms: f64) {
        self.loops.insert(
            name.to_owned(),
            LoopHealth {
                at: at_ms,
                ok,
            },
        );
        if let Some(error) = error {
            self.last_error = Some(error);
        }
        self.state = "running".into();
        self.last_heartbeat_at = at_ms;
    }

    pub fn heartbeat(&mut self, at_ms: f64) {
        self.last_heartbeat_at = at_ms;
    }

    pub fn set_state(&mut self, state: &str) {
        self.state = state.to_owned();
    }

    /// A change is a new state, restart count, error, managed list or a change
    /// in which loops are healthy. Repeated healthy ticks keep the same file.
    fn signature(&self) -> String {
        let mut loops = self
            .loops
            .iter()
            .map(|(name, health)| format!("{name}:{}", health.ok))
            .collect::<Vec<_>>();
        loops.sort();
        serde_json::to_string(&(
            &self.state,
            self.restarts,
            &self.last_error,
            &self.managed,
            loops,
        ))
        .unwrap_or_default()
    }

    /// Atomically write to `state/service-loops.json` when the signature moved.
    /// Returns whether a write happened (useful in tests).
    pub fn write(&mut self, pacer_home: &Path) -> io::Result<bool> {
        let signature = self.signature();
        if signature == self.last_signature {
            return Ok(false);
        }
        let path = pacer_home.join("state").join("service-loops.json");
        fsutil::write_json_atomic(&path, self)?;
        self.last_signature = signature;
        Ok(true)
    }
}

/// A mutex around the in-memory health document. Each loop task records its
/// own ticks; the service thread writes the merged document.
pub type SharedHealth = std::sync::Arc<Mutex<Health>>;

pub fn lock(health: &SharedHealth) -> MutexGuard<'_, Health> {
    #[allow(clippy::unwrap_used)]
    health.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
