//! A service-owned stale-while-revalidate value, mirroring `src/serve/read-cache.ts`.
//!
//! Rebuilds start later than the turn that marks a value stale, so even the
//! synchronous prefix of a builder cannot delay a warm read. A rebuild that
//! fails never discards a value that was successfully built; only a cold
//! failure (no value at all) surfaces as `None` to the route.
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// The maximum age before a cached value is marked stale and rebuilt.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(1);

pub(crate) type SnapshotBuild = Box<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>> + Send>>
        + Send
        + Sync,
>;

struct Inner {
    value: Option<Value>,
    built_at: Option<Instant>,
    pending: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Clone)]
pub(crate) struct ReadCache {
    inner: Arc<Mutex<Inner>>,
}

impl Default for ReadCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                value: None,
                built_at: None,
                pending: None,
            })),
        }
    }

    /// Serve the freshest value. A warm and unexpired value is served
    /// immediately; an expired value is served while a rebuild runs in the
    /// background; a cold call builds synchronously and reflects its failure.
    pub(crate) async fn get(&self, build: SnapshotBuild) -> Option<Value> {
        let mut inner = self.inner.lock().await;
        if let Some(value) = inner.value.clone() {
            let stale = inner.built_at.map_or(true, |at| at.elapsed() >= MAX_AGE);
            if stale && inner.pending.is_none() {
                inner.pending = Some(self.spawn_refresh(build));
            }
            return Some(value);
        }
        // Cold: build synchronously; a fresh failure leaves no value behind.
        let value = build().await?;
        inner.value = Some(value.clone());
        inner.built_at = Some(Instant::now());
        Some(value)
    }

    /// Wait out any in-flight rebuild, then build again immediately. Used to
    /// make a `mode.hold` visible to the next snapshot read.
    pub(crate) async fn refresh_after_pending(&self, build: SnapshotBuild) -> Option<Value> {
        let pending = self.inner.lock().await.pending.take();
        if let Some(pending) = pending {
            let _ = pending.await;
        }
        let value = build().await;
        let mut inner = self.inner.lock().await;
        if let Some(value) = &value {
            inner.value = Some(value.clone());
            inner.built_at = Some(Instant::now());
        }
        inner.pending = None;
        value
    }

    /// Drop a pending rebuild on shutdown.
    #[allow(dead_code)]
    pub(crate) async fn stop(&self) {
        let pending = self.inner.lock().await.pending.take();
        if let Some(pending) = pending {
            pending.abort();
        }
    }

    fn spawn_refresh(&self, build: SnapshotBuild) -> tokio::task::JoinHandle<()> {
        let inner = self.inner.clone();
        tokio::task::spawn(async move {
            if let Some(value) = build().await {
                let mut guard = inner.lock().await;
                guard.value = Some(value);
                guard.built_at = Some(Instant::now());
            }
        })
    }
}
