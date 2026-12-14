//! Observations for policy plugins (S2.13): `tasks.read` and `events.subscribe`.
//!
//! A policy plugin may read tasks and subscribe to events only while a `policy.before` or
//! `diagnostic.ping` call is pending (the doctor and the gate are the two admissions), only
//! when it declared the capability, the person granted it, and `policyObservations` was
//! negotiated. A work grant never subscribes. The subscription belongs to the plugin's
//! child, not to the call: it keeps delivering `$/event` notifications (future events
//! only, a bounded queue, a `reset` event when the queue would overflow) until the child
//! exits, the plugin is disabled or loses the grant, or a delivery fails. Reads in the
//! middle of an event (outside a call) are not served yet: they are denied (S2.14).

use crate::{Host, seams::Observations};
use pacer_foundation::Ctx;
use pacer_plugin_host::{
    EventSubscription, POLICY_EVENT_TYPES, ParsedManifest, ReadContext, ReadOwner,
};
use pacer_plugin_runtime::PluginLane;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, atomic::Ordering},
    time::Duration,
};

/// How often a subscription asks for new events (TS `eventPumpMs`).
const PUMP: Duration = Duration::from_millis(100);
/// How long one `$/event` line may wait on the child's stdin.
const DELIVER: Duration = Duration::from_secs(5);
/// A result must fit one transport frame.
pub(crate) const MAX_RESULT: usize = 1024 * 1024 - 4096;

/// The live subscriptions, by plugin id.
#[derive(Default)]
pub(crate) struct Feeds(Mutex<HashMap<String, Active>>);

impl Feeds {
    pub(crate) fn lock(&self) -> MutexGuard<'_, HashMap<String, Active>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(crate) struct Active {
    sub: EventSubscription,
    lane: Arc<PluginLane>,
    ctx: Ctx,
}

/// What a session needs to answer observations.
pub(crate) struct Observe {
    pub source: Arc<dyn Observations>,
    /// Subscribe to `types`; the answer is the read owner's token.
    pub subscribe: Arc<dyn Fn(Vec<String>) -> Result<String, String> + Send + Sync>,
}

/// Validate `capability.tasks.read` and `capability.tasks.list` parameters.
pub(crate) fn task_params(
    method: &str,
    p: &Value,
) -> Option<(Option<String>, Option<Vec<String>>, usize)> {
    const STATES: [&str; 8] = [
        "queued",
        "running",
        "done",
        "partial",
        "failed",
        "limit",
        "stopped",
        "needs_input",
    ];
    let object = p.as_object()?;
    if method == "capability.tasks.read" {
        let id = p["id"]
            .as_str()
            .filter(|s| object.len() == 1 && !s.is_empty() && s.encode_utf16().count() <= 128)?;
        return Some((Some(id.to_owned()), None, 0));
    }
    if object.keys().any(|k| k != "states" && k != "limit") {
        return None;
    }
    let limit = match object.get("limit") {
        None => 100,
        Some(v) => {
            let n = pacer_plugin_host::js_semantics::safe_u64(v)?;
            if !(1..=500).contains(&n) {
                return None;
            }
            n as usize
        }
    };
    let states = match object.get("states") {
        None => None,
        Some(v) => {
            let list = v.as_array().filter(|a| a.len() <= 8)?;
            let mut out = Vec::new();
            for item in list {
                let s = item.as_str().filter(|s| STATES.contains(s))?;
                out.push(s.to_owned());
            }
            Some(out)
        }
    };
    Some((None, states, limit))
}

pub(crate) fn event_types(params: &Value) -> Option<Vec<String>> {
    let object = params.as_object().filter(|o| o.len() == 1)?;
    let list = object.get("types")?.as_array()?;
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let name = item.as_str().filter(|s| POLICY_EVENT_TYPES.contains(s))?;
        if out.iter().any(|seen| seen == name) {
            return None;
        }
        out.push(name.to_owned());
    }
    (!out.is_empty() && out.len() <= 32).then_some(out)
}

impl Host {
    /// Plug in the task reads and event feed of the service. Call before the first request.
    pub fn set_observations(&self, source: Arc<dyn Observations>) {
        let _ = self.observations.set(source);
    }

    /// The observation access of one call, when a source is installed.
    pub(crate) fn observe_for(
        &self,
        ctx: &Ctx,
        id: &str,
        lane: &Arc<PluginLane>,
        manifest: &ParsedManifest,
        granted: &[String],
    ) -> Option<Observe> {
        let source = self.observations.get()?.clone();
        let me = self.me.clone();
        let (ctx, id, lane, manifest, granted) = (
            ctx.clone(),
            id.to_owned(),
            lane.clone(),
            manifest.clone(),
            granted.to_vec(),
        );
        Some(Observe {
            source,
            subscribe: Arc::new(move |types| {
                let host = me.upgrade().ok_or("pacer is stopping")?;
                host.subscribe_events(&ctx, &id, &lane, &manifest, &granted, &types)
            }),
        })
    }

    fn subscribe_events(
        self: &Arc<Self>,
        ctx: &Ctx,
        id: &str,
        lane: &Arc<PluginLane>,
        manifest: &ParsedManifest,
        granted: &[String],
        types: &[String],
    ) -> Result<String, String> {
        let source = self
            .observations
            .get()
            .ok_or("events are not available")?
            .clone();
        // Future events only: the cursor starts where the feed is now.
        let cursor = source.events(ctx, 0)?.last;
        let (weak, still, name) = (Arc::downgrade(self), ctx.clone(), id.to_owned());
        let alive = Arc::downgrade(lane);
        let current = Arc::new(move || {
            let (Some(host), Some(lane)) = (weak.upgrade(), alive.upgrade()) else {
                return false;
            };
            lane.process().is_alive() && host.observer_allowed(&still, &name)
        });
        let owner = ReadOwner::new(
            ReadContext {
                home: ctx.home.clone(),
                pacer_home: ctx.pacer_home.clone(),
                env: ctx.env.clone(),
                now: ctx.now,
            },
            manifest,
            granted,
            current,
        )
        .map_err(|e| e.to_string())?;
        let token = owner.token().to_owned();
        let sub = EventSubscription::new(owner, types, cursor).map_err(|e| e.to_string())?;
        let replaced = self.feeds.lock().insert(
            id.to_owned(),
            Active {
                sub,
                lane: lane.clone(),
                ctx: ctx.clone(),
            },
        );
        if let Some(mut old) = replaced {
            old.sub.retire(false);
        }
        self.start_pump();
        Ok(token)
    }

    /// The plugin is still enabled and still holds `events.subscribe`.
    fn observer_allowed(&self, ctx: &Ctx, id: &str) -> bool {
        let Ok((raw, _)) = self.grants(ctx) else {
            return false;
        };
        self.runnable(ctx, id).is_ok()
            && raw["installed"][id]["capabilities"]
                .as_array()
                .is_some_and(|c| c.iter().any(|v| v == "events.subscribe"))
    }

    fn start_pump(self: &Arc<Self>) {
        if self.pumping.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(PUMP).await;
                let Some(host) = weak.upgrade() else { break };
                if !host.pump_all().await {
                    break;
                }
            }
        });
    }

    /// One tick. False when no subscription is left (the pump stops).
    async fn pump_all(self: &Arc<Self>) -> bool {
        let ids: Vec<String> = self.feeds.lock().keys().cloned().collect();
        if ids.is_empty() {
            self.pumping.store(false, Ordering::SeqCst);
            // A subscription made between the check and the store would be missed: if one
            // arrived and nobody restarted the pump, this tick carries on.
            return !self.feeds.lock().is_empty() && !self.pumping.swap(true, Ordering::SeqCst);
        }
        for id in ids {
            self.pump_one(&id).await;
        }
        true
    }

    async fn pump_one(self: &Arc<Self>, id: &str) {
        let Some(source) = self.observations.get().cloned() else {
            return;
        };
        let (cursor, ctx) = {
            let mut feeds = self.feeds.lock();
            let Some(active) = feeds.get(id) else { return };
            if !active.sub.active() || !active.lane.process().is_alive() {
                feeds.remove(id);
                return;
            }
            (active.sub.cursor(), active.ctx.clone())
        };
        let read = tokio::task::spawn_blocking(move || source.events(&ctx, cursor)).await;
        let Ok(Ok(batch)) = read else {
            self.retire_feed(id, "event generation or projection unavailable");
            return;
        };
        if self
            .feeds
            .lock()
            .get_mut(id)
            .is_none_or(|a| a.sub.pump(batch).is_err())
        {
            self.retire_feed(id, "event subscription is no longer granted");
            return;
        }
        loop {
            let next = {
                let mut feeds = self.feeds.lock();
                let Some(active) = feeds.get_mut(id) else {
                    return;
                };
                active
                    .sub
                    .next_delivery()
                    .map(|event| event.map(|e| (e, active.lane.clone())))
            };
            let (event, lane) = match next {
                Ok(Some(pair)) => pair,
                Ok(None) => return,
                Err(_) => {
                    self.retire_feed(id, "event subscription is no longer granted");
                    return;
                }
            };
            let sent = lane
                .process()
                .notify_bounded("$/event", event, DELIVER, || Ok(()))
                .await
                .is_ok();
            if let Some(active) = self.feeds.lock().get_mut(id) {
                active.sub.delivered(sent);
            }
            if !sent {
                self.retire_feed(id, "event notification delivery failed");
                return;
            }
        }
    }

    /// Drop the subscription and stop the child: a plugin that cannot be fed is not left
    /// running as if it were observing.
    fn retire_feed(self: &Arc<Self>, id: &str, reason: &str) {
        if let Some(mut gone) = self.feeds.lock().remove(id) {
            gone.sub.retire(true);
        }
        self.remember(id, reason);
        let host = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let _ = host.stop(&id).await;
        });
    }

    pub(crate) fn drop_feed(&self, id: &str) {
        if let Some(mut gone) = self.feeds.lock().remove(id) {
            gone.sub.retire(true);
        }
    }
}

/// `{ok, readOwner}`: the subscription's acknowledgement.
pub(crate) fn acknowledgement(token: &str) -> Value {
    json!({"ok": true, "readOwner": token})
}
