use crate::{CoreEffects, Health, LoopError, ServiceLoop, StopFlag};
use pacer_foundation::Ctx;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinHandle;

pub struct ServiceLoops {
    stop: StopFlag,
    health: Arc<Health>,
    handles: Vec<JoinHandle<()>>,
}

fn jittered(base: Duration, jitter: Duration) -> Duration {
    if jitter.is_zero() {
        return base;
    }
    let max_ms = jitter.as_millis() as u64;
    let extra = (pacer_foundation::ctx::unix_now() * 1000.0) as u64 % (max_ms + 1);
    base + Duration::from_millis(extra)
}

fn fresh_ctx(home: &PathBuf, pacer_home: &PathBuf, env: &HashMap<String, String>) -> Ctx {
    Ctx::with(
        home.clone(),
        pacer_home.clone(),
        env.clone(),
        pacer_foundation::ctx::unix_now(),
    )
}

impl ServiceLoops {
    /// Starts each loop: single-flight per loop (a tick never overlaps itself), fresh `Ctx` per tick
    /// with `now` from the wall clock (as `fresh()` in background-worker.ts:57-59).
    pub fn start(
        home: PathBuf,
        pacer_home: PathBuf,
        env: HashMap<String, String>,
        loops: Vec<Arc<dyn ServiceLoop>>,
    ) -> Self {
        let stop = StopFlag::new();
        let names: Vec<_> = loops.iter().map(|l| l.spec().name).collect();
        let health = Arc::new(Health::new(&pacer_home, &names));
        let mut handles = Vec::new();
        for loop_ in loops {
            let stop = stop.clone();
            let health = health.clone();
            let home = home.clone();
            let pacer_home = pacer_home.clone();
            let env = env.clone();
            handles.push(tokio::spawn(async move {
                let spec = loop_.spec();
                let first = jittered(spec.first_delay, spec.jitter);
                tokio::select! {
                    _ = tokio::time::sleep(first) => {}
                    _ = wait_stopped(&stop) => { return; }
                }
                loop {
                    if stop.stopped() {
                        break;
                    }
                    let ctx = fresh_ctx(&home, &pacer_home, &env);
                    let result = loop_.tick(&ctx, &stop).await;
                    match result {
                        Ok(()) => health.record_tick(spec.name, true, None),
                        Err(e) => health.record_tick(spec.name, false, Some(e.to_string())),
                    }
                    if stop.stopped() {
                        break;
                    }
                    let wait = jittered(spec.every, spec.jitter);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = wait_stopped(&stop) => { break; }
                    }
                }
            }));
        }
        Self {
            stop,
            health,
            handles,
        }
    }

    /// Sets the stop flag, waits up to `grace` for in-flight ticks, then aborts.
    pub async fn stop(self, grace: Duration) {
        self.stop.stop();
        let start = tokio::time::Instant::now();
        loop {
            if self.handles.iter().all(|h| h.is_finished()) {
                break;
            }
            if start.elapsed() >= grace {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for h in &self.handles {
            if !h.is_finished() {
                h.abort();
            }
        }
        for h in self.handles {
            let _ = h.await;
        }
        self.health.mark_stopped();
    }

    pub fn health(&self) -> &Arc<Health> {
        &self.health
    }

    pub fn stop_flag(&self) -> &StopFlag {
        &self.stop
    }
}

async fn wait_stopped(stop: &StopFlag) {
    while !stop.stopped() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// One pass of one loop, for `_service-tick` and parity tests.
pub async fn tick_once(loop_: &dyn ServiceLoop, ctx: &Ctx) -> Result<(), LoopError> {
    let stop = StopFlag::new();
    loop_.tick(ctx, &stop).await
}

// keep CoreEffects import used (re-exported in lib)
#[allow(dead_code)]
fn _use(_: &dyn CoreEffects) {}
