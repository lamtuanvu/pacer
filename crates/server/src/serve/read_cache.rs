//! A service-owned stale-while-revalidate value, mirroring `src/serve/read-cache.ts`.
//!
//! Rebuilds start later than the turn that marks a value stale, so even the
//! synchronous prefix of a builder cannot delay a warm read. A rebuild that
//! fails never discards a value that was successfully built; only a cold
//! failure (no value at all) surfaces as `None` to the route.
use pacer_foundation::api::CoreError;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Replace the `status` of a Core snapshot wire body (`{ protocol, seq, snapshot }`)
/// with the service's native status. An error from the cache keeps Core's value:
/// the front door never turns a snapshot Core could build into an error.
pub(crate) fn overlay_status(body: &mut Value, status: Result<Value, CoreError>) {
    if let (Ok(status), Some(snapshot)) = (status, body.get_mut("snapshot"))
        && let Some(map) = snapshot.as_object_mut()
    {
        map.insert("status".into(), status);
    }
}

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
    generation: u64,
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
                generation: 0,
            })),
        }
    }

    /// Serve the freshest value. A warm and unexpired value is served
    /// immediately; an expired value is served while a rebuild runs in the
    /// background; a cold call builds synchronously and reflects its failure.
    pub(crate) async fn get(&self, build: SnapshotBuild) -> Option<Value> {
        let mut inner = self.inner.lock().await;
        if let Some(value) = inner.value.clone() {
            let stale = inner.built_at.is_none_or(|at| at.elapsed() >= MAX_AGE);
            // A finished handle is no rebuild in flight: a task that panicked or
            // was aborted never cleared `pending`, which would freeze the cache.
            let idle = inner.pending.as_ref().is_none_or(|task| task.is_finished());
            if stale && idle {
                inner.generation = inner.generation.wrapping_add(1);
                let generation = inner.generation;
                inner.pending = Some(self.spawn_refresh(build, generation));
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
        let pending = {
            let mut inner = self.inner.lock().await;
            // Supersede any in-flight rebuild so it cannot clobber this result.
            inner.generation = inner.generation.wrapping_add(1);
            inner.pending.take()
        };
        if let Some(pending) = pending {
            let _ = pending.await;
        }
        let value = build().await;
        let mut inner = self.inner.lock().await;
        if let Some(value) = &value {
            inner.value = Some(value.clone());
            inner.built_at = Some(Instant::now());
        }
        value
    }

    /// Drop a pending rebuild on shutdown.
    #[allow(dead_code)]
    pub(crate) async fn stop(&self) {
        let pending = {
            let mut inner = self.inner.lock().await;
            inner.generation = inner.generation.wrapping_add(1);
            inner.pending.take()
        };
        if let Some(pending) = pending {
            pending.abort();
        }
    }

    fn spawn_refresh(&self, build: SnapshotBuild, generation: u64) -> tokio::task::JoinHandle<()> {
        let inner = self.inner.clone();
        tokio::task::spawn(async move {
            let value = build().await;
            let mut guard = inner.lock().await;
            if guard.generation != generation {
                return;
            }
            if let Some(value) = value {
                guard.value = Some(value);
                guard.built_at = Some(Instant::now());
            }
            // Clear pending so the next stale read can schedule another rebuild.
            // A failed rebuild must not freeze the cache or discard a good value.
            guard.pending = None;
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn overlay_status_replaces_the_status_and_keeps_core_on_an_error() {
        let mut body = serde_json::json!({"protocol": "3.0.0", "seq": 1, "snapshot": {"status": {"from": "core"}}});
        overlay_status(&mut body, Ok(serde_json::json!({"from": "native"})));
        assert_eq!(body["snapshot"]["status"]["from"], "native");
        overlay_status(
            &mut body,
            Err(pacer_foundation::api::CoreError::new(
                pacer_foundation::api::Code::Unavailable,
                "status is warming up",
            )),
        );
        assert_eq!(body["snapshot"]["status"]["from"], "native");
        let mut starting = serde_json::json!({"snapshot": {"service": {"starting": true}}});
        overlay_status(&mut starting, Ok(serde_json::json!({"from": "native"})));
        assert_eq!(starting["snapshot"]["status"]["from"], "native");
    }

    fn counting(calls: &Arc<AtomicUsize>, delay_ms: u64) -> SnapshotBuild {
        let calls = calls.clone();
        Box::new(move || {
            let calls = calls.clone();
            Box::pin(async move {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                Some(serde_json::json!({ "n": n }))
            })
        })
    }

    async fn expire(cache: &ReadCache) {
        cache.inner.lock().await.built_at = Some(Instant::now() - MAX_AGE * 5);
    }

    async fn settle(cache: &ReadCache) {
        let pending = cache.inner.lock().await.pending.take();
        if let Some(pending) = pending {
            let _ = pending.await;
        }
    }

    #[tokio::test]
    async fn every_stale_read_schedules_a_rebuild() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = ReadCache::new();
        assert_eq!(cache.get(counting(&calls, 0)).await.unwrap()["n"], 1);
        for round in 2..=4 {
            expire(&cache).await;
            // Served stale; the rebuild lands afterwards, with no mode op.
            assert_eq!(
                cache.get(counting(&calls, 0)).await.unwrap()["n"],
                round - 1
            );
            // Do not take `pending`: the task itself must clear it.
            for _ in 0..200 {
                if cache.inner.lock().await.pending.is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(cache.inner.lock().await.pending.is_none(), "pending stuck");
            assert_eq!(calls.load(Ordering::SeqCst), round);
        }
    }

    #[tokio::test]
    async fn concurrent_stale_readers_share_one_rebuild() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = ReadCache::new();
        cache.get(counting(&calls, 0)).await.unwrap();
        expire(&cache).await;
        let readers: Vec<_> = (0..8)
            .map(|_| {
                let cache = cache.clone();
                let build = counting(&calls, 100);
                tokio::spawn(async move { cache.get(build).await })
            })
            .collect();
        for reader in readers {
            assert_eq!(reader.await.unwrap().unwrap()["n"], 1);
        }
        settle(&cache).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_panicking_rebuild_does_not_freeze_the_cache() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = ReadCache::new();
        cache.get(counting(&calls, 0)).await.unwrap();
        expire(&cache).await;
        let boom: SnapshotBuild = Box::new(|| Box::pin(async { panic!("builder panic") }));
        assert_eq!(cache.get(boom).await.unwrap()["n"], 1);
        let handle = cache.inner.lock().await.pending.take().unwrap();
        assert!(handle.await.is_err());
        // Put the dead handle back as a crashed task would have left it.
        let dead = tokio::spawn(async { panic!("dead") });
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while !dead.is_finished() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        cache.inner.lock().await.pending = Some(dead);
        assert_eq!(cache.get(counting(&calls, 0)).await.unwrap()["n"], 1);
        settle(&cache).await;
        assert_eq!(cache.get(counting(&calls, 0)).await.unwrap()["n"], 2);
    }

    #[tokio::test]
    async fn a_failed_rebuild_keeps_the_value_and_retries() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = ReadCache::new();
        cache.get(counting(&calls, 0)).await.unwrap();
        expire(&cache).await;
        let fail: SnapshotBuild = Box::new(|| Box::pin(async { None }));
        assert_eq!(cache.get(fail).await.unwrap()["n"], 1);
        for _ in 0..200 {
            if cache.inner.lock().await.pending.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(cache.inner.lock().await.pending.is_none());
        assert_eq!(cache.get(counting(&calls, 0)).await.unwrap()["n"], 1);
        settle(&cache).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
