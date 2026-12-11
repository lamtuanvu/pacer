//! Notifications (R61): the level, the delivery ledger `state/notified.json` (7 days, 30 min
//! cooldown per id) and the two ways a notification leaves. With a presenter client registered
//! the pump publishes a `notify` entity and the client shows it. Otherwise the [`Notifier`]
//! delivers it, bounded to 5 s, title 256 and body 2048 characters. The real OS notifier is S2.4;
//! the default here delivers nothing, and tests use [`RecordingNotifier`].
use pacer_foundation::{
    Ctx, fsutil,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::{
    attention::Item,
    clients,
    notify::{self, Candidate},
};
use pacer_store::publish;
use serde_json::{Value, json};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// What a notifier receives. Title and body are already clipped.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub key: String,
    pub title: String,
    pub body: String,
    pub url: String,
}

/// Delivers one notification outside the clients. `Ok(false)` means "not delivered, try again
/// on the next pass"; an error is logged by the caller and treated the same way.
pub trait Notifier: Send + Sync {
    fn deliver(&self, ctx: &Ctx, message: &Message) -> Result<bool, String>;
}

/// The default: nothing is installed to show a notification.
pub struct NullNotifier;
impl Notifier for NullNotifier {
    fn deliver(&self, _: &Ctx, _: &Message) -> Result<bool, String> {
        Ok(false)
    }
}

/// Records every message and reports it delivered (tests).
#[derive(Default)]
pub struct RecordingNotifier {
    messages: Mutex<Vec<Message>>,
    refuse: AtomicBool,
}
impl RecordingNotifier {
    pub fn new() -> Self {
        Self::default()
    }
    /// Makes later deliveries report `false`.
    pub fn refuse(&self, refuse: bool) {
        self.refuse.store(refuse, Ordering::SeqCst);
    }
    pub fn messages(&self) -> Vec<Message> {
        self.messages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}
impl Notifier for RecordingNotifier {
    fn deliver(&self, _: &Ctx, message: &Message) -> Result<bool, String> {
        if self.refuse.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.messages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(message.clone());
        Ok(true)
    }
}

/// `off`, `important` (default) or `all`, from `settings.json`.
pub fn level(ctx: &Ctx) -> String {
    let settings: Option<Value> = fsutil::read_json(&ctx.pacer_home.join("settings.json"));
    settings
        .as_ref()
        .and_then(|s| s["notifications"].as_str())
        .filter(|l| ["off", "important", "all"].contains(l))
        .unwrap_or("important")
        .to_owned()
}

fn message(candidate: &Candidate) -> Message {
    let plugin = notify::plugin_message(&candidate.data);
    let text = |t: &pacer_lifecycle::JsText| String::from_utf16_lossy(&t.0);
    Message {
        key: plugin.key.clone(),
        title: text(&plugin.title),
        body: text(&plugin.body),
        url: plugin.url.clone(),
    }
}

fn presenters(ctx: &Ctx) -> Vec<Value> {
    let raw: Value =
        fsutil::read_json(&ctx.pacer_home.join("state/clients.json")).unwrap_or(Value::Null);
    clients::presenters(&clients::read(&raw), ctx.now)
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Decides, delivers and acknowledges notifications for the attention `items`. `events` are the
/// events this tick published; at level `all` they add mode changes and settled tasks. Returns
/// the `notify` entities published for presenter clients. `acknowledged` runs once every eligible
/// candidate was delivered (or none qualified).
pub fn dispatch(
    ctx: &Ctx,
    items: &[Value],
    events: &[Value],
    notifier: &dyn Notifier,
    acknowledged: impl FnOnce(),
) -> Vec<Value> {
    let options = LockOptions {
        timeout: Duration::from_secs(5),
        ..LockOptions::default()
    };
    let result = with_lock(ctx, "notifications", options, || {
        let path = ctx.pacer_home.join("state/notified.json");
        let raw: Value = fsutil::read_json(&path).unwrap_or_else(|| json!({}));
        let mut ledger = notify::retain(&raw, ctx.now);
        let level = level(ctx);
        let items: Vec<Item> = items.iter().map(Item::from_value).collect();
        let mut candidates = notify::candidates(&items, &level, &ledger, ctx.now);
        notify::transitions(&mut candidates, &items, &level, events);
        let mut sent = Vec::new();
        let mut failed = false;
        for candidate in &candidates {
            if ledger.get(&candidate.key).is_some() {
                continue;
            }
            let presenters = presenters(ctx);
            let mut data = candidate.data.clone();
            let delivered = if notify::assign_presenters(&mut data, &presenters) {
                let Ok(value) = serde_json::to_value(&data) else {
                    failed = true;
                    continue;
                };
                let event = json!({"type":"entity","data":{"kind":"notify","id":candidate.key,"value":value}});
                let report = publish(ctx, std::slice::from_ref(&event));
                let ok = report.transports.contains(&"outbox");
                if ok {
                    sent.push(event);
                }
                ok
            } else {
                matches!(notifier.deliver(ctx, &message(candidate)), Ok(true))
            };
            failed |= !delivered;
            if delivered {
                notify::record_delivery(
                    &mut ledger,
                    &candidate.key,
                    ctx.now,
                    true,
                    candidate.ack_keys.as_deref(),
                );
                let _ = fsutil::write_json_atomic(&path, &ledger);
            }
        }
        let _ = fsutil::write_json_atomic(&path, &ledger);
        if !failed {
            acknowledged();
        }
        sent
    });
    result.unwrap_or_default()
}
