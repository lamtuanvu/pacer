//! Notifications (R61): the level, the delivery ledger `state/notified.json` (7 days, 30 min
//! cooldown per id) and the two ways a notification leaves. With a presenter client registered
//! the pump publishes a `notify` entity and the client shows it. Otherwise the [`Notifier`]
//! delivers it, bounded to 5 s, title 256 and body 2048 characters. The real OS notifier is
//! [`crate::notifier_os::OsNotifier`] (S2.4), and [`crate::notifier_plugins::PluginNotifier`] adds the
//! installed ones; [`NullNotifier`] delivers nothing, and tests use
//! [`RecordingNotifier`]. The delivery ledger is read and written under the `notifications` lock,
//! but a notifier is never called while that lock is held.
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
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

/// The longest a single delivery may take before the pump stops waiting for it. It exceeds the
/// OS notifier's own 5 s so a late success is still recorded. Notifier implementations must
/// bound themselves; an abandoned thread lives until its `deliver` returns.
pub const DELIVER_BOUND: Duration = Duration::from_secs(6);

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
    /// False when this notifier can never show anything on this machine (no platform command,
    /// nothing installed). Such candidates are not retried and do not keep recovered
    /// notifications pending; a presenter client or a later start with a notifier picks up new ones.
    fn available(&self, _: &Ctx) -> bool {
        true
    }
    /// A pass over the waiting notifications, named by their keys, begins.
    fn begin_pass(&self, _waiting: &[&str]) {}
    /// Where the notification `key` stands in a pass: the smallest first, and in their own order when equal.
    fn turn(&self, _key: &str) -> u64 {
        0
    }
    /// The longest one delivery may take. A notifier must end within it by itself.
    fn bound(&self, _: &Ctx) -> Duration {
        DELIVER_BOUND
    }
}

/// The default: nothing is installed to show a notification.
pub struct NullNotifier;
impl Notifier for NullNotifier {
    fn deliver(&self, _: &Ctx, _: &Message) -> Result<bool, String> {
        Ok(false)
    }
    fn available(&self, _: &Ctx) -> bool {
        false
    }
}

/// Runs one delivery on its own thread and waits at most `bound`. A delivery that is still
/// running then counts as not delivered; its thread is left to finish (the OS notifier kills
/// its own child at the same bound).
fn deliver_bounded(
    ctx: &Ctx,
    notifier: &Arc<dyn Notifier>,
    message: Message,
    bound: Duration,
) -> bool {
    let (tx, rx) = mpsc::channel();
    let (ctx, notifier) = (ctx.clone(), Arc::clone(notifier));
    let spawned = std::thread::Builder::new()
        .name("notify-deliver".into())
        .spawn(move || {
            let _ = tx.send(notifier.deliver(&ctx, &message));
        });
    spawned.is_ok() && matches!(rx.recv_timeout(bound), Ok(Ok(true)))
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

/// A candidate that needs the notifier (no presenter was live when it was decided).
struct Pending {
    candidate: Candidate,
    message: Message,
}

fn lock_options() -> LockOptions {
    LockOptions {
        timeout: Duration::from_secs(5),
        ..LockOptions::default()
    }
}

/// Decides, delivers and acknowledges notifications for the attention `items`. `events` are the
/// events this tick published; at level `all` they add mode changes and settled tasks. Returns
/// the `notify` entities published for presenter clients. `acknowledged` runs once every eligible
/// candidate was delivered (or none qualified).
///
/// Three steps, so the OS call never runs under the `notifications` lock: decide and publish
/// to presenters under the lock; deliver through the notifier without it (each call bounded by
/// [`Notifier::bound`]); record the deliveries under the lock again.
///
/// Precondition: one caller at a time per home (the pump, which the scheduler ticks serially and
/// `run/runtime.lock` admits once per home). Nothing else stops two callers from delivering the
/// same candidate between steps 1 and 3. A notifier that is
/// [`Notifier::available`] false counts as nothing to retry: it does not block `acknowledged`.
pub fn dispatch(
    ctx: &Ctx,
    items: &[Value],
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
    acknowledged: impl FnOnce(),
) -> Vec<Value> {
    match dispatch_checked(ctx, items, events, notifier, acknowledged) {
        Ok(sent) => sent,
        Err(error) => {
            eprintln!("pacer: notification dispatch failed: {error}");
            Vec::new()
        }
    }
}

/// Fallible dispatch used by ticks that must retain a failed ledger handoff.
pub fn dispatch_checked(
    ctx: &Ctx,
    items: &[Value],
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
    acknowledged: impl FnOnce(),
) -> io::Result<Vec<Value>> {
    dispatch_with_diagnostic(ctx, items, events, notifier, acknowledged, |line| {
        eprintln!("{line}")
    })
}

/// Diagnostic injection keeps recovery observable without invoking an OS adapter.
pub fn dispatch_with_diagnostic(
    ctx: &Ctx,
    items: &[Value],
    events: &[Value],
    notifier: &Arc<dyn Notifier>,
    acknowledged: impl FnOnce(),
    diagnostic: impl Fn(&str),
) -> io::Result<Vec<Value>> {
    let path = ctx.pacer_home.join("state/notified.json");
    let decided = with_lock(ctx, "notifications", lock_options(), || {
        let raw = read_ledger(&path, &diagnostic)?;
        let mut ledger = notify::retain(&raw, ctx.now);
        let level = level(ctx);
        let items: Vec<Item> = items.iter().map(Item::from_value).collect();
        let mut candidates = notify::candidates(&items, &level, &ledger, ctx.now);
        notify::transitions(&mut candidates, &items, &level, events);
        let mut sent = Vec::new();
        let mut pending = Vec::new();
        let mut queued: std::collections::HashSet<String> = Default::default();
        let mut failed = false;
        for candidate in &candidates {
            // Keys already queued in this pass (or covered by their ack keys) are delivered once.
            if ledger.get(&candidate.key).is_some() || queued.contains(&candidate.key) {
                continue;
            }
            let presenters = presenters(ctx);
            let mut data = candidate.data.clone();
            if !notify::assign_presenters(&mut data, &presenters) {
                if notifier.available(ctx) {
                    queued.insert(candidate.key.clone());
                    queued.extend(candidate.ack_keys.iter().flatten().cloned());
                    pending.push(Pending {
                        candidate: candidate.clone(),
                        message: message(candidate),
                    });
                }
                continue;
            }
            let Ok(value) = serde_json::to_value(&data) else {
                failed = true;
                continue;
            };
            let event =
                json!({"type":"entity","data":{"kind":"notify","id":candidate.key,"value":value}});
            let report = publish(ctx, std::slice::from_ref(&event));
            if report.transports.contains(&"outbox") {
                sent.push(event);
                record(&mut ledger, ctx, candidate);
                write_ledger(&path, &ledger)?;
            } else {
                failed = true;
            }
        }
        write_ledger(&path, &ledger)?;
        Ok::<_, io::Error>((sent, pending, failed))
    })
    .map_err(io::Error::other)?;
    let (sent, mut pending, mut failed) = decided?;
    // No lock is held here: a slow or hung notifier cannot stall other writers of the ledger.
    let asked = pending.len();
    let keys: Vec<&str> = pending.iter().map(|p| p.message.key.as_str()).collect();
    notifier.begin_pass(&keys);
    pending.sort_by_key(|p| notifier.turn(&p.message.key));
    let delivered: Vec<Candidate> = pending
        .into_iter()
        .filter_map(|p| {
            deliver_bounded(ctx, notifier, p.message, notifier.bound(ctx)).then_some(p.candidate)
        })
        .collect();
    if !delivered.is_empty() {
        let recorded = with_lock(ctx, "notifications", lock_options(), || {
            let raw = read_ledger(&path, &diagnostic)?;
            let mut ledger = notify::retain(&raw, ctx.now);
            for candidate in &delivered {
                record(&mut ledger, ctx, candidate);
            }
            write_ledger(&path, &ledger)
        })
        .map_err(io::Error::other)?;
        recorded?;
    }
    // A candidate the notifier declined or timed out on stays pending for the next pass.
    failed |= delivered.len() < asked;
    if !failed {
        acknowledged();
    }
    Ok(sent)
}

fn record(ledger: &mut Value, ctx: &Ctx, candidate: &Candidate) {
    notify::record_delivery(
        ledger,
        &candidate.key,
        ctx.now,
        true,
        candidate.ack_keys.as_deref(),
    );
}

fn write_ledger(path: &Path, ledger: &Value) -> io::Result<()> {
    fsutil::write_private(path, pacer_js_json::stringify(ledger).as_bytes())
}

// Called only under `notifications`. Replace before logging/delivery, so even a
// declined notification or another tick sees the recovered document only once.
fn read_ledger(path: &Path, diagnostic: &impl Fn(&str)) -> io::Result<Value> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(e),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(value),
        Err(_) => {
            let empty = json!({});
            write_ledger(path, &empty)?;
            diagnostic("pacer: invalid notification ledger; starting a new ledger");
            Ok(empty)
        }
    }
}
