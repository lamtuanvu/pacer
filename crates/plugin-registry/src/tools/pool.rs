//! `CallAdmission` for tool and command calls (`src/plugins/admission.ts`, `tool-call.ts`): four run and
//! sixteen wait, and one place is kept for a plugin with no call running. Each plugin has its own two
//! places first, so a call waiting behind its plugin's busy calls holds no shared one.
use pacer_foundation::api::{Code, CoreError};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::{
    sync::oneshot,
    time::{Instant, timeout_at},
};

pub(super) const SHARED: usize = 4;
pub(super) const PER_PLUGIN: usize = 2;
pub(super) const WAITING: usize = 16;

#[derive(Default)]
struct State {
    active: usize,
    held: HashMap<String, usize>,
    /// Whose call waits, and how it is told; a caller that gave up has a closed end.
    queued: VecDeque<(String, oneshot::Sender<Place>)>,
}

pub(super) struct Pool {
    limit: usize,
    /// The last places go only to an owner that holds none.
    reserve: usize,
    label: String,
    state: Mutex<State>,
}

/// One running call. Dropping it lets the first waiting call that may start in.
pub(super) struct Place(Arc<Pool>, String);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.leave(&self.1);
    }
}

impl State {
    fn may_start(&self, pool: &Pool, owner: &str) -> bool {
        self.active < pool.limit
            && (!self.held.contains_key(owner) || self.active < pool.limit - pool.reserve)
    }

    fn take(&mut self, owner: &str) {
        self.active += 1;
        *self.held.entry(owner.to_owned()).or_default() += 1;
    }

    fn give_back(&mut self, owner: &str) {
        self.active -= 1;
        if let Some(n) = self.held.get_mut(owner) {
            *n -= 1;
            if *n == 0 {
                self.held.remove(owner);
            }
        }
    }
}

impl Pool {
    pub(super) fn new(limit: usize, reserve: usize, label: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            limit,
            reserve,
            label: label.into(),
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn leave(self: &Arc<Self>, owner: &str) {
        let next: Vec<_> = {
            let mut state = self.state();
            state.give_back(owner);
            state.queued.retain(|(_, tell)| !tell.is_closed());
            // One call that leaves can open two places: its own, and the kept one for its plugin's waiting
            // call when that plugin now holds none.
            std::iter::from_fn(|| {
                let next = (0..state.queued.len())
                    .find(|i| state.may_start(self, &state.queued[*i].0))
                    .and_then(|i| state.queued.remove(i))?;
                state.take(&next.0);
                Some(next)
            })
            .collect()
        };
        for (owner, tell) in next {
            // A caller that gave up just now gets its place dropped, which lets the next one in.
            let _ = tell.send(Place(self.clone(), owner));
        }
    }

    pub(super) async fn enter(
        self: &Arc<Self>,
        owner: &str,
        until: Instant,
    ) -> Result<Place, CoreError> {
        let answer = {
            let mut state = self.state();
            if state.may_start(self, owner) {
                state.take(owner);
                return Ok(Place(self.clone(), owner.to_owned()));
            }
            state.queued.retain(|(_, tell)| !tell.is_closed());
            if state.queued.len() >= WAITING {
                return Err(CoreError::new(
                    Code::PluginUnavailable,
                    format!("{} capacity exhausted", self.label),
                ));
            }
            let (tell, answer) = oneshot::channel();
            state.queued.push_back((owner.to_owned(), tell));
            answer
        };
        match timeout_at(until, answer).await {
            Ok(Ok(place)) => Ok(place),
            _ => Err(CoreError::new(
                Code::PluginTimeout,
                "plugin call passed its absolute deadline",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::Duration;

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }
    async fn soon(pool: &Arc<Pool>, owner: &str) -> Result<Place, CoreError> {
        pool.enter(owner, Instant::now() + Duration::from_millis(30))
            .await
    }

    /// Two busy plugins cannot take the last place from a third.
    #[tokio::test]
    async fn the_last_place_is_for_a_plugin_with_no_call_running() {
        let pool = Pool::new(SHARED, 1, "plugin tool call");
        let a = pool.enter("a", later()).await.unwrap();
        let _a = pool.enter("a", later()).await.unwrap();
        let _b = pool.enter("b", later()).await.unwrap();
        let refused = soon(&pool, "b").await.err().unwrap();
        assert_eq!(refused.code, Code::PluginTimeout);
        let _c = soon(&pool, "c").await.unwrap();
        let (freed, waited) = tokio::join!(
            async {
                tokio::task::yield_now().await;
                drop(a);
            },
            pool.enter("d", later())
        );
        let () = freed;
        assert!(waited.is_ok());
    }

    /// b's last call leaves: a's waiting call takes its place, and b's own waiting call the kept one.
    #[tokio::test]
    async fn a_call_that_leaves_lets_in_every_call_that_may_start() {
        let pool = Pool::new(SHARED, 1, "plugin tool call");
        let _a = pool.enter("a", later()).await.unwrap();
        let _a2 = pool.enter("a", later()).await.unwrap();
        let b = pool.enter("b", later()).await.unwrap();
        let (a3, b2, ()) = tokio::join!(
            pool.enter("a", later()),
            pool.enter("b", Instant::now() + Duration::from_secs(1)),
            async {
                while pool.state().queued.len() < 2 {
                    tokio::task::yield_now().await;
                }
                drop(b);
            }
        );
        assert!(a3.is_ok() && b2.is_ok());
        assert_eq!(pool.state().active, SHARED);
    }

    #[tokio::test]
    async fn sixteen_wait_and_one_that_gives_up_leaves_its_place() {
        let pool = Pool::new(1, 0, "plugin fx tool call");
        let held = pool.enter("fx", later()).await.unwrap();
        let queue = |pool: &Arc<Pool>| {
            let pool = pool.clone();
            tokio::spawn(async move { pool.enter("fx", later()).await.map(|_| ()) })
        };
        let waiting: Vec<_> = (0..WAITING).map(|_| queue(&pool)).collect();
        while pool.state().queued.len() < WAITING {
            tokio::task::yield_now().await;
        }
        let full = pool.enter("fx", later()).await.err().unwrap();
        assert_eq!(full.message, "plugin fx tool call capacity exhausted");
        for task in waiting {
            task.abort();
            let _ = task.await;
        }
        let next = queue(&pool);
        while pool.state().queued.len() != 1 {
            tokio::task::yield_now().await;
        }
        drop(held);
        assert!(next.await.unwrap().is_ok());
        assert_eq!(pool.state().active, 0);
    }
}
