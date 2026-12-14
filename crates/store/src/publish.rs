use crate::file::js_number;
use crate::outbox::{
    append_outbox_for_publish, read_latest, read_outbox_since, reduce, rotate_outbox, write_latest,
};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use serde_json::{Value, json};
use std::{io, time::Duration};

#[derive(Debug, Default)]
pub struct PublishReport {
    pub seq: u64,
    pub transports: Vec<&'static str>,
    pub errors: Vec<String>,
}

/// Serializes the outbox and snapshot under the same cross-runtime `link` lock.
/// Like the TypeScript publisher, persistence failures are returned in the report.
pub fn publish(ctx: &Ctx, events: &[Value]) -> PublishReport {
    publish_with(ctx, events, None)
}

/// Runs before the lines are appended, under the `link` lock. An error cancels the append and is
/// reported like any other persistence failure (the pump stages its publication receipt here).
pub type BeforeAppend<'a> = &'a dyn Fn(&[Value]) -> io::Result<()>;

type Hook = std::sync::Arc<dyn Fn() + Send + Sync>;
static HOOKS: std::sync::Mutex<Vec<Hook>> = std::sync::Mutex::new(Vec::new());

/// Process-local wake-up after a successful publish (the TypeScript `subscribeOutbox`). Readers
/// still poll, because another process may be the writer.
pub fn on_publish(hook: impl Fn() + Send + Sync + 'static) {
    HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(std::sync::Arc::new(hook));
}

/// Wakes the process-local readers. The pump calls it after a recovery replay too.
pub fn notify_published() {
    // Snapshot under the lock, call after releasing it: a hook may publish or add a hook.
    let hooks: Vec<Hook> = HOOKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for hook in hooks {
        hook();
    }
}

pub fn publish_with(
    ctx: &Ctx,
    events: &[Value],
    before_append: Option<BeforeAppend<'_>>,
) -> PublishReport {
    publish_with_hooks(ctx, events, before_append, None)
}

/// `after_append` runs between the append and the `latest.json` write (a crash-test seam).
pub fn publish_with_hooks(
    ctx: &Ctx,
    events: &[Value],
    before_append: Option<BeforeAppend<'_>>,
    after_append: Option<BeforeAppend<'_>>,
) -> PublishReport {
    publish_from(ctx, || Ok(events.to_vec()), before_append, after_append)
}

/// Builds events under the outbox lock. The callback must not acquire the link lock.
/// Used by disk scanners so concurrent publishers cannot append stale state.
pub fn publish_from(
    ctx: &Ctx,
    build: impl FnOnce() -> io::Result<Vec<Value>>,
    before_append: Option<BeforeAppend<'_>>,
    after_append: Option<BeforeAppend<'_>>,
) -> PublishReport {
    let mut report = PublishReport::default();
    let mut had_events = false;
    let options = LockOptions {
        timeout: Duration::from_secs(5),
        ..LockOptions::default()
    };
    let result = with_lock(ctx, "link", options, || -> io::Result<u64> {
        let mut snapshot = read_latest(ctx);
        for pending in read_outbox_since(ctx, snapshot["seq"].as_f64().unwrap_or(0.0))? {
            if pending["seq"].as_f64() != snapshot["seq"].as_f64().map(|seq| seq + 1.0) {
                return Err(io::Error::other(
                    "outbox sequence gap; latest snapshot requires recovery",
                ));
            }
            snapshot = reduce(
                &snapshot,
                &pending["envelope"],
                pending["at"].as_f64().unwrap_or(ctx.now),
            );
        }
        let events = build()?;
        had_events = !events.is_empty();
        let mut entries = Vec::new();
        for event in &events {
            snapshot = reduce(&snapshot, event, ctx.now);
            entries.push(json!({"seq":snapshot["seq"],"at":js_number(ctx.now),"envelope":event}));
        }
        if !entries.is_empty() {
            if let Some(before) = before_append {
                before(&entries)?;
            }
            append_outbox_for_publish(ctx, &entries)?;
            if let Some(after) = after_append {
                after(&entries)?;
            }
            write_latest(ctx, &snapshot)?;
            rotate_outbox(ctx)?;
        }
        Ok(snapshot["seq"].as_f64().unwrap_or(0.0) as u64)
    });
    match result {
        Ok(Ok(seq)) => {
            report.seq = seq;
            report.transports.push("outbox");
            if had_events {
                notify_published();
            }
        }
        Ok(Err(e)) => report.errors.push(format!("outbox: {e}")),
        Err(e) => report.errors.push(format!("outbox: {e}")),
    }
    report
}

/// Publishes the activity entity first, then the config refresh, matching TS ordering.
pub fn publish_config_change(ctx: &Ctx, area: &str) -> io::Result<PublishReport> {
    crate::activity::append_activity(
        ctx,
        json!({"kind":"config","level":"info","text":format!("Configuration changed · {area}")}),
    )?;
    Ok(publish(
        ctx,
        &[json!({"type":"config","data":{"area":area,"at":js_number(ctx.now)}})],
    ))
}
